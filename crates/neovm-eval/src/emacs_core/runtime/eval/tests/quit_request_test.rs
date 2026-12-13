//! `QuitRequest`: the cross-thread C-g request the input bridges raise and
//! the evaluator drains (see `attention.rs`).

use super::QuitRequest;
use crate::emacs_core::eval::Context;
use neovm_value::value::Value;

#[test]
fn quit_request_raises_takes_and_clears() {
    let request = QuitRequest::new();
    assert!(!request.is_requested(), "a new request is lowered");
    assert!(!request.take(), "taking a lowered request reports nothing");

    request.request();
    request.request();
    assert!(request.is_requested(), "a raise is visible to the poll");
    assert!(request.take(), "the first take consumes the raise");
    assert!(!request.is_requested());
    assert!(!request.take(), "a raise is consumed exactly once");

    request.request();
    request.clear();
    assert!(!request.is_requested(), "clear lowers a raised request");
}

#[test]
fn quit_request_clones_share_one_flag() {
    let request = QuitRequest::new();
    let bridge = request.clone();
    bridge.request();
    assert!(
        request.is_requested(),
        "the evaluator sees the bridge's raise"
    );
    assert!(request.take());
    assert!(
        !bridge.is_requested(),
        "the evaluator's take lowers the bridge's copy too"
    );
}

/// The process word counts raised requests, not raises: a second raise of a
/// raised request adds nothing, a take removes exactly what the raise added,
/// and a request dropped while raised gives its unit back.
#[test]
fn quit_request_counts_raised_cells_exactly() {
    use crate::emacs_core::eval::ASYNC_ATTENTION;
    let count = || ASYNC_ATTENTION.raised_quit_requests_for_test();
    let base = count();
    let a = QuitRequest::new();
    let b = QuitRequest::new();
    a.request();
    a.request();
    assert_eq!(count(), base + 1, "raising a raised request adds nothing");
    b.request();
    assert_eq!(count(), base + 2, "each raised cell counts once");
    assert!(a.take());
    assert_eq!(count(), base + 1);
    assert!(!a.take(), "a second take finds nothing");
    assert_eq!(count(), base + 1, "and removes nothing");
    let b_clone = b.clone();
    drop(b);
    assert_eq!(count(), base + 1, "a live clone keeps the raise");
    drop(b_clone);
    assert_eq!(
        count(),
        base,
        "the last handle of a raised request releases its unit"
    );
    let c = QuitRequest::new();
    c.request();
    c.clear();
    drop(c);
    assert_eq!(count(), base, "a cleared request owes nothing at drop");
}

/// A raised request is what the safe point's fast test sees: the word goes
/// nonzero, `maybe_quit_hot_ok` refuses, and the drain lowers both.
#[test]
fn a_raised_quit_request_sends_the_safe_point_to_its_slow_path() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    assert!(ctx.maybe_quit_hot_ok(), "nothing pending at start");
    ctx.quit_requested.request();
    assert_ne!(crate::emacs_core::eval::ASYNC_ATTENTION.load(), 0);
    assert!(
        !ctx.maybe_quit_hot_ok(),
        "a raised request is due at the next safe point"
    );
    let err = ctx
        .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect_err("the drain signals quit");
    assert!(format!("{err:?}").contains("quit"), "{err:?}");
    assert!(!ctx.quit_requested.is_requested());
    ctx.set_quit_flag_value(Value::NIL);
    assert_eq!(crate::emacs_core::eval::ASYNC_ATTENTION.load(), 0);
    assert!(ctx.maybe_quit_hot_ok());
}

/// A raise from another thread -- the input bridge's shape -- reaches the
/// evaluator's next safe point as a `quit` signal, and the request is
/// drained so the following poll does not fire again.
#[test]
fn quit_request_from_another_thread_interrupts_an_evaluator_loop() {
    use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
    use std::sync::atomic::{AtomicBool, Ordering};

    static EXPIRED: AtomicBool = AtomicBool::new(false);
    fn keep_going(
        _ctx: &mut Context,
        _args: Vec<Value>,
    ) -> Result<Value, neovm_value::error::Flow> {
        Ok(Value::bool_val(!EXPIRED.load(Ordering::Relaxed)))
    }

    crate::test_utils::init_test_tracing();
    EXPIRED.store(false, Ordering::Release);
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::new(
        "qtest-quit-loop-keep-going",
        NativeFn::ContextVec(keep_going),
        SubrArity::new(0, Some(0)),
    ));
    let bridge = ctx.quit_requested.clone();
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let done_bg = std::sync::Arc::clone(&done);
    let raiser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        bridge.request();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done_bg.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !done_bg.load(Ordering::Acquire) {
            EXPIRED.store(true, Ordering::Release);
        }
    });
    let result = ctx.eval_str("(let ((i 0)) (while (qtest-quit-loop-keep-going) (setq i (1+ i))))");
    done.store(true, Ordering::Release);
    raiser.join().expect("raiser thread");
    match result {
        Err(e) => {
            let msg = format!("{e}");
            assert!(msg.contains("quit"), "expected quit, got: {msg}");
        }
        Ok(v) => panic!("expected a quit signal, got {v:?}"),
    }
    assert!(
        !ctx.quit_requested.is_requested(),
        "the safe point drained the request"
    );
    assert!(ctx.maybe_quit_hot_ok() || !ctx.quit_flag_value().is_nil());
    ctx.set_quit_flag_value(Value::NIL);
    assert!(
        ctx.maybe_quit_hot_ok(),
        "nothing is pending after the drain"
    );
}

/// GNU `handle_interrupt` (`src/keyboard.c:12714-12720`) tracks
/// `force_quit_count`: pressing C-g three times while `quit-flag` stays
/// non-nil clears `inhibit-quit` so stuck `inhibit-quit` loops remain
/// interruptible.
#[test]
fn three_quit_requests_clear_inhibit_quit_and_interrupt_loop() {
    use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
    use std::sync::atomic::{AtomicBool, Ordering};

    static LOOP_ENTERED: AtomicBool = AtomicBool::new(false);
    static MAIN_DONE: AtomicBool = AtomicBool::new(false);
    static TIMED_OUT: AtomicBool = AtomicBool::new(false);
    static LOOP_ITERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn mark_loop_entered(
        _ctx: &mut Context,
        _args: Vec<Value>,
    ) -> Result<Value, neovm_value::error::Flow> {
        LOOP_ENTERED.store(true, Ordering::Release);
        LOOP_ITERS.fetch_add(1, Ordering::Release);
        Ok(Value::bool_val(!TIMED_OUT.load(Ordering::Relaxed)))
    }

    crate::test_utils::init_test_tracing();
    LOOP_ENTERED.store(false, Ordering::Release);
    MAIN_DONE.store(false, Ordering::Release);
    TIMED_OUT.store(false, Ordering::Release);
    LOOP_ITERS.store(0, Ordering::Release);
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::new(
        "qtest-mark-inhibit-loop-entered",
        NativeFn::ContextVec(mark_loop_entered),
        SubrArity::new(0, Some(0)),
    ));
    let bridge = ctx.quit_requested.clone();
    let raiser = std::thread::spawn(move || -> Result<(), String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !LOOP_ENTERED.load(Ordering::Acquire) {
            if MAIN_DONE.load(Ordering::Acquire) || std::time::Instant::now() >= deadline {
                TIMED_OUT.store(true, Ordering::Release);
                return Err("timed out waiting for inhibit-quit loop entry".to_string());
            }
            std::thread::yield_now();
        }
        // Under the #18052 ONE RULE, the first two raises while `inhibit-quit`
        // is non-nil stay pending in `quit_requested` (not drained into the
        // local `quit_flag`) while the loop keeps running; the third triggers
        // GNU `force_quit_count == 3` and clears `inhibit-quit`.
        let mut first_err: Option<String> = None;
        for raise_idx in 0..2 {
            bridge.request();
            let before = LOOP_ITERS.load(Ordering::Acquire);
            while LOOP_ITERS.load(Ordering::Acquire) < before + 8 {
                if MAIN_DONE.load(Ordering::Acquire) || std::time::Instant::now() >= deadline {
                    first_err.get_or_insert_with(|| {
                        format!(
                            "loop stopped or timed out after raise #{} (iters={})",
                            raise_idx + 1,
                            LOOP_ITERS.load(Ordering::Acquire)
                        )
                    });
                    break;
                }
                std::thread::yield_now();
            }
            if !bridge.is_requested() {
                first_err.get_or_insert_with(|| {
                    format!(
                        "raise #{} under inhibit-quit was drained out of quit_requested",
                        raise_idx + 1
                    )
                });
            }
        }
        bridge.request();
        // Watchdog bound: if the 3rd raise somehow failed to interrupt the
        // inhibit-quit loop within `deadline`, trip `TIMED_OUT` so the Lisp
        // loop exits cleanly instead of spinning forever (#18433).
        while !MAIN_DONE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !MAIN_DONE.load(Ordering::Acquire) {
            TIMED_OUT.store(true, Ordering::Release);
            first_err.get_or_insert_with(|| {
                "timed out waiting for 3rd C-g to interrupt inhibit-quit loop".to_string()
            });
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    });
    let result = ctx.eval_str(
        "(let ((inhibit-quit t))
           (setq qtest-inhibit-iters 0 qtest-saw-qf nil)
           (while (qtest-mark-inhibit-loop-entered)
             (if quit-flag (setq qtest-saw-qf t))
             (setq qtest-inhibit-iters (1+ qtest-inhibit-iters))))",
    );
    MAIN_DONE.store(true, Ordering::Release);
    raiser
        .join()
        .expect("raiser thread")
        .unwrap_or_else(|err| panic!("{err}"));
    match result {
        Err(e) => {
            let msg = format!("{e}");
            assert!(msg.contains("quit"), "expected quit, got: {msg}");
        }
        Ok(v) => panic!("expected forced quit signal after 3 C-g presses, got {v:?}"),
    }
    assert!(
        LOOP_ENTERED.load(Ordering::Acquire),
        "loop must have entered inhibit-quit body before C-g presses"
    );
    assert_eq!(
        ctx.eval_str("qtest-saw-qf").unwrap(),
        Value::T,
        "Lisp polling quit-flag under inhibit-quit must observe t without draining quit_requested"
    );
    assert!(
        ctx.eval_str("qtest-inhibit-iters")
            .unwrap()
            .as_fixnum()
            .is_some_and(|n| n > 0),
        "loop must have executed iterations under inhibit-quit before forced quit"
    );
    assert!(
        ctx.inhibit_quit.is_nil(),
        "inhibit-quit binding must unwind cleanly after forced quit"
    );
    assert!(!ctx.quit_requested.is_requested());
}

/// Three rapid C-g raises before a single `maybe_quit` poll must still count
/// as three interrupts rather than collapsing into a single boolean flag.
#[test]
fn three_batched_quit_requests_clear_inhibit_quit() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_variable("inhibit-quit", Value::T);

    // Two raises while inhibit-quit is non-nil must NOT clear inhibit-quit and
    // must stay in `quit_requested` (not drained into per-Context `quit_flag`),
    // while Lisp reads of `quit-flag` still observe `t` (#18052).
    ctx.quit_requested.request();
    ctx.quit_requested.request();
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("two C-g presses must still respect inhibit-quit");
    assert!(ctx.quit_requested.is_requested());
    assert!(ctx.raw_quit_flag_value().is_nil());
    assert_eq!(ctx.quit_flag_value(), Value::T);
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    assert!(ctx.inhibit_quit.is_truthy());

    // The third C-g clears inhibit-quit and signals quit.
    ctx.quit_requested.request();
    let err = ctx
        .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect_err("third C-g must clear inhibit-quit and signal quit");
    assert!(format!("{err:?}").contains("quit"), "{err:?}");
    assert!(ctx.inhibit_quit.is_nil());
    assert!(!ctx.quit_requested.is_requested());

    // After quit-flag is cleared, the count resets to 1 on the next C-g.
    ctx.set_variable("inhibit-quit", Value::T);
    ctx.quit_requested.request();
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("first C-g after reset must respect inhibit-quit again");
    assert!(ctx.inhibit_quit.is_truthy());
    assert!(ctx.quit_requested.is_requested());

    // Explicit `(setq quit-flag nil)` clears BOTH `quit_flag` and `quit_requested`.
    ctx.eval_str("(setq quit-flag nil)").unwrap();
    assert!(!ctx.quit_requested.is_requested());
    assert!(ctx.quit_flag_value().is_nil());
    ctx.quit_requested.request();
    ctx.quit_requested.request();
    ctx.quit_requested.request();
    let err = ctx
        .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect_err("three batched C-g presses must force quit");
    assert!(format!("{err:?}").contains("quit"), "{err:?}");
    assert!(ctx.inhibit_quit.is_nil());
}

/// Direct quit-interrupt recording follows the GNU `force_quit_count == 3`
/// rule (`src/keyboard.c:12714-12720`).
#[test]
fn three_record_quit_interrupts_clear_inhibit_quit() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_variable("inhibit-quit", Value::T);

    ctx.record_quit_interrupts(1);
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("1st C-g respects inhibit-quit");
    assert!(ctx.inhibit_quit.is_truthy());

    ctx.record_quit_interrupts(1);
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("2nd C-g respects inhibit-quit");
    assert!(ctx.inhibit_quit.is_truthy());

    ctx.record_quit_interrupts(1);
    let err = ctx
        .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect_err("3rd C-g clears inhibit-quit and signals quit");
    assert!(format!("{err:?}").contains("quit"), "{err:?}");
    assert!(ctx.inhibit_quit.is_nil());
}

/// Regression test for review B1: one physical C-g delivered through both the
/// input bridge (`quit_requested.request()`) and keyboard input handling
/// (`request_quit_from_keyboard_input`) must never be counted twice, and
/// `clear_quit_flag_after_read_char_under_inhibit_quit` clears `quit-flag`
/// (GNU `src/keyboard.c:2809-2812,3834`).
#[test]
fn request_quit_from_keyboard_input_reconciles_bridge_and_clears_quit_flag_under_inhibit_quit() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_variable("inhibit-quit", Value::T);

    // Ordering A: keyboard input consumes the queued bridge unit before maybe_quit.
    ctx.quit_requested.request();
    ctx.request_quit_from_keyboard_input();
    assert!(ctx.quit_flag_value().is_truthy());
    assert!(!ctx.quit_requested.is_requested());
    assert_eq!(ctx.quit_requested.force_quit_count_for_test(), 1);
    ctx.clear_quit_flag_after_read_char_under_inhibit_quit();
    assert!(ctx.quit_flag_value().is_nil());
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("no leftover quit after keyboard C-g under inhibit-quit");

    // Ordering B: maybe_quit runs under inhibit-quit before keyboard input runs.
    // Under #18052, maybe_quit does NOT drain `quit_requested` while
    // `inhibit-quit` is non-nil; `request_quit_from_keyboard_input` consumes
    // the single pending bridge press once.
    ctx.quit_requested.request();
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("maybe_quit respects inhibit-quit on first C-g");
    assert!(ctx.quit_requested.is_requested());
    assert!(ctx.raw_quit_flag_value().is_nil());
    assert_eq!(ctx.quit_flag_value(), Value::T);
    ctx.request_quit_from_keyboard_input();
    assert_eq!(
        ctx.quit_requested.force_quit_count_for_test(),
        1,
        "keyboard input path must count the bridge press exactly once"
    );
    assert!(!ctx.quit_requested.is_requested());
    ctx.clear_quit_flag_after_read_char_under_inhibit_quit();
    assert!(
        ctx.quit_flag_value().is_nil(),
        "GNU keyboard.c:2811-2812 clears quit-flag when returning C-g under inhibit-quit"
    );

    // Three sequential bridge+keyboard C-g pairs under inhibit-quit never force quit.
    for _ in 0..3 {
        ctx.quit_requested.request();
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .expect("inhibit-quit must remain active");
        ctx.request_quit_from_keyboard_input();
        ctx.clear_quit_flag_after_read_char_under_inhibit_quit();
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .expect("quit-flag was cleared on return so inhibit-quit stays active");
    }
    assert!(ctx.quit_flag_value().is_nil());
    assert!(ctx.inhibit_quit.is_truthy());

    // Without inhibit-quit, one C-g delivered through both bridge and queue counts once.
    ctx.set_variable("inhibit-quit", Value::NIL);
    ctx.quit_requested.clear();
    ctx.quit_requested.request();
    ctx.request_quit_from_keyboard_input();
    assert!(!ctx.quit_requested.is_requested());
    assert_eq!(ctx.quit_requested.force_quit_count_for_test(), 1);
    assert!(ctx.quit_flag_value().is_truthy());
    let err = ctx
        .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect_err("without inhibit-quit, maybe_quit signals quit");
    assert!(format!("{err:?}").contains("quit"), "{err:?}");
}

/// Coalesced `RawTtyBytes` chunks count every embedded 0x07 quit byte and
/// `QuitRequest::request_n` / `consume_one` maintain exact press accounting.
#[test]
fn raw_tty_bytes_counts_each_quit_byte() {
    use crate::emacs_core::eval::keyboard::InputEvent;

    let chunk = InputEvent::raw_tty_bytes_for_terminal(vec![0x07, b'x', 0x07, 0x07], 0);
    assert_eq!(chunk.default_quit_count(), 3);
    assert!(chunk.requests_default_quit());

    let req = QuitRequest::new();
    req.request_n(3);
    assert!(req.consume_one());
    assert!(req.is_requested());
    assert_eq!(req.take_count(), 2);
    assert!(!req.is_requested());
    assert!(!req.consume_one());
}

/// Default quit-char detection matches GNU `src/keyboard.c:2178-2203,3776-3788`:
/// plain `C-g` and raw `\x07` request quit, while modified chords like
/// `A-C-g`, `M-C-g`, and `C-S-g` do not.
#[test]
fn is_default_quit_char_matches_gnu_modifiers() {
    use crate::emacs_core::eval::keyboard::{KeyEvent, Modifiers};

    assert!(KeyEvent::char_with_mods('g', Modifiers::ctrl()).is_default_quit_char());
    assert!(KeyEvent::char('\x07').is_default_quit_char());

    let mut alt_ctrl = Modifiers::ctrl();
    alt_ctrl.alt = true;
    assert!(!KeyEvent::char_with_mods('g', alt_ctrl).is_default_quit_char());

    let mut shift_ctrl = Modifiers::ctrl();
    shift_ctrl.shift = true;
    assert!(!KeyEvent::char_with_mods('g', shift_ctrl).is_default_quit_char());

    let mut meta_ctrl = Modifiers::ctrl();
    meta_ctrl.meta = true;
    assert!(!KeyEvent::char_with_mods('g', meta_ctrl).is_default_quit_char());

    assert!(!KeyEvent::char('g').is_default_quit_char());
}

/// #18052 ONE RULE: while `inhibit-quit` is non-nil, `maybe_quit()` must leave
/// `quit_requested` in the shared World (and `self.quit_flag` nil), while EVERY
/// Lisp read path (interpreter, `symbol-value`, `defvaralias`, bytecode, and
/// JIT-compiled code) observes `quit-flag` as `t` without draining it, and
/// explicit `(setq quit-flag nil)` / `(let ((quit-flag nil)) ...)` matches GNU.
#[test]
fn inhibit_quit_preserves_quit_requested_while_all_lisp_readers_see_t() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_variable("inhibit-quit", Value::T);
    ctx.eval_str("(defvaralias 'qtest-qf-alias 'quit-flag)")
        .expect("define defvaralias to quit-flag");
    ctx.eval_str(
        r#"(fset 'qtest-read-qf-bc (make-byte-code 0 "\010\207" [quit-flag] 1))
           (fset 'qtest-read-qf-alias-bc (make-byte-code 0 "\010\207" [qtest-qf-alias] 1))"#,
    )
    .expect("define bytecode reader functions");
    // Compile both bytecode readers to the native JIT tier when JIT is enabled,
    // and assert `is_compiled_for_test` so the test genuinely exercises JIT codegen.
    #[cfg(feature = "jit")]
    {
        use crate::emacs_core::bytecode::chunk::ByteCodeFunctionExt;
        use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
        use crate::emacs_core::jit::RuntimeStateTieringExt;
        for name in ["qtest-read-qf-bc", "qtest-read-qf-alias-bc"] {
            let bc_val = ctx
                .eval_str(&format!("(symbol-function '{name})"))
                .expect("symbol-function");
            let bc = bc_val.get_bytecode_data().expect("bytecode function");
            // SAFETY: this test owns the sole `Context` on this thread.
            unsafe {
                crate::emacs_core::jit::cache::prepare_entry_for_test(&mut ctx, bc);
            }
            assert!(
                crate::emacs_core::jit::cache::is_compiled_for_test(
                    bc.jit_runtime().compiled_id_or_assign()
                ),
                "{name} must reach JIT compiled tier so the test exercises JIT quit-flag reads"
            );
        }
    }
    assert_eq!(ctx.eval_str("(qtest-read-qf-bc)").unwrap(), Value::NIL);
    assert_eq!(
        ctx.eval_str("(qtest-read-qf-alias-bc)").unwrap(),
        Value::NIL
    );

    // Raise C-g under inhibit-quit = t.
    ctx.quit_requested.request();
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("maybe_quit under inhibit-quit must not signal");
    assert!(
        ctx.quit_requested.is_requested(),
        "maybe_quit under inhibit-quit must leave quit_requested in shared World"
    );
    assert!(
        ctx.raw_quit_flag_value().is_nil(),
        "per-Context raw quit_flag must remain nil while unconsumed"
    );
    assert_eq!(
        ctx.quit_flag_value(),
        Value::T,
        "GNU visible quit_flag_value() must project pending QuitRequest as t"
    );

    // Every Lisp read tier observes `t` WITHOUT consuming `quit_requested`.
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T, "interpreter");
    assert_eq!(
        ctx.eval_str("(symbol-value 'quit-flag)").unwrap(),
        Value::T,
        "symbol-value"
    );
    assert_eq!(
        ctx.eval_str("qtest-qf-alias").unwrap(),
        Value::T,
        "interpreter alias"
    );
    assert_eq!(
        ctx.eval_str("(qtest-read-qf-bc)").unwrap(),
        Value::T,
        "bytecode / JIT"
    );
    assert_eq!(
        ctx.eval_str("(qtest-read-qf-alias-bc)").unwrap(),
        Value::T,
        "bytecode alias"
    );
    assert!(
        ctx.quit_requested.is_requested(),
        "Lisp reads of quit-flag must NOT consume quit_requested"
    );

    // `(let ((quit-flag nil)) ...)` hides the pending quit inside the let and
    // restores `t` upon unbind, matching GNU `specbind(Qquit_flag, Qnil)`.
    let inner = ctx
        .eval_str("(let ((quit-flag nil)) (list quit-flag (qtest-read-qf-bc)))")
        .expect("let-bind quit-flag nil");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &inner),
        "(nil nil)"
    );
    assert_eq!(
        ctx.eval_str("quit-flag").unwrap(),
        Value::T,
        "outer quit-flag must be restored to t after inner let unbinds"
    );

    // Explicit `(setq quit-flag nil)` clears BOTH `quit_flag` and `quit_requested`.
    ctx.quit_requested.request();
    ctx.eval_str("(setq quit-flag nil)")
        .expect("setq quit-flag nil");
    assert!(!ctx.quit_requested.is_requested());
    assert!(ctx.quit_flag_value().is_nil());
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::NIL);
    assert_eq!(ctx.eval_str("(qtest-read-qf-bc)").unwrap(), Value::NIL);

    // Alias `(setq qtest-qf-alias nil)` also clears `quit_requested`.
    ctx.quit_requested.request();
    ctx.eval_str("(setq qtest-qf-alias nil)")
        .expect("setq alias nil");
    assert!(!ctx.quit_requested.is_requested());
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::NIL);

    // `(makunbound 'quit-flag)` signals error like GNU and preserves pending QuitRequest.
    ctx.quit_requested.request();
    let err = ctx
        .eval_str("(makunbound 'quit-flag)")
        .expect_err("makunbound quit-flag must signal error like GNU");
    assert!(format!("{err:?}").contains("error"), "{err:?}");
    assert!(
        ctx.quit_requested.is_requested(),
        "failed makunbound must not clear pending QuitRequest"
    );
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    ctx.eval_str("(setq quit-flag nil)").unwrap();
}

#[test]
fn f1_unwind_protect_cleanup_suspends_pending_quit_request_like_gnu() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.set_inhibit_quit_value(Value::T);
    // Raise pending C-g under inhibit-quit = t, then run the exact GNU form
    // from CG-18052-INDEPENDENT-READ.md F1: cleanup binds inhibit-quit to nil
    // and must run to completion without quitting partway, then restore quit-flag t.
    ctx.quit_requested.request();
    let result = ctx
        .eval_str(
            r#"(let ((log nil))
                 (condition-case nil
                     (unwind-protect
                         (error "x")
                       (let ((inhibit-quit nil))
                         (setq log (cons 'a log))
                         (setq log (cons 'b log))))
                   (error (setq log (cons 'e log))))
                 (list (nreverse log) quit-flag))"#,
        )
        .expect("F1: unwind-protect cleanup must NOT quit partway");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &result),
        "((a b e) t)",
        "F1: GNU returns ((a b e) t)"
    );
    // Epoch-based suspension preserves `quit_requested` in the shared World
    // without draining it into per-Context `raw_quit_flag` (single copy!).
    assert!(
        ctx.raw_quit_flag_value().is_nil() && ctx.quit_requested.is_requested(),
        "F1: unwind-protect cleanup must suspend epoch without draining QuitRequest into raw quit_flag"
    );

    // Exiting a plain `(let ((x 1)) ...)` under `inhibit-quit = t` MUST NOT
    // drain `quit_requested` into `raw_quit_flag` either.
    ctx.eval_str("(let ((x 1)) x)").unwrap();
    assert!(
        ctx.raw_quit_flag_value().is_nil() && ctx.quit_requested.is_requested(),
        "exiting let under inhibit-quit must leave QuitRequest unconsumed in shared World"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();
    assert!(!ctx.quit_requested.is_requested());
    assert!(ctx.raw_quit_flag_value().is_nil());
}

#[test]
fn f2_writes_and_let_unbind_replace_one_cell_without_double_counting_cg() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.set_inhibit_quit_value(Value::T);

    // 1. (set-default 'quit-flag nil) while pending must clear pending and read nil.
    ctx.quit_requested.request();
    ctx.eval_str("(set-default 'quit-flag nil)")
        .expect("set-default nil");
    assert!(
        !ctx.quit_requested.is_requested(),
        "F2: set-default nil must clear pending QuitRequest"
    );
    assert_eq!(
        ctx.eval_str("quit-flag").unwrap(),
        Value::NIL,
        "F2: quit-flag must read nil after set-default nil"
    );

    // 2. Non-nil write (setq quit-flag t) while pending replaces the one cell
    //    (must clear pending so one C-g is never stored twice!).
    ctx.quit_requested.request();
    ctx.eval_str("(setq quit-flag t)").expect("setq t");
    assert!(
        !ctx.quit_requested.is_requested(),
        "F2: (setq quit-flag t) replaces the one cell and must clear pending"
    );
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // 3. (let ((quit-flag t)) ...) while pending replaces the one cell.
    ctx.quit_requested.request();
    ctx.eval_str("(let ((quit-flag t)) quit-flag)").unwrap();
    assert!(
        !ctx.quit_requested.is_requested(),
        "F2: unbinding (let ((quit-flag t)) ...) must not leave pending alongside raw t"
    );
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // 4. C-g arriving INSIDE (let ((quit-flag nil)) ...) is preserved across unbind
    //    (GNU eval.c:3940-3961), AND stored ONCE (not doubled in raw + pending!).
    let mark = ctx.specpdl.len();
    ctx.specbind_resolved(ctx.quit_flag_symbol, Value::NIL)
        .expect("specbind quit-flag nil");
    ctx.quit_requested.request();
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    ctx.unbind_to(mark);
    assert_eq!(
        ctx.eval_str("quit-flag").unwrap(),
        Value::T,
        "B: C-g inside (let ((quit-flag nil)) ...) must survive unbind like GNU"
    );
    assert!(
        ctx.raw_quit_flag_value().is_nil() || !ctx.quit_requested.is_requested(),
        "F2: surviving C-g must not be stored in both raw mirror and pending"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();
    assert!(!ctx.quit_requested.is_requested());
    assert!(ctx.raw_quit_flag_value().is_nil());
}

#[test]
fn f4_default_value_toplevel_and_buffer_local_value_and_watchers_see_projected_quit_flag() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();

    let vals = ctx
        .eval_str(
            "(list (default-value 'quit-flag)
                   (default-toplevel-value 'quit-flag)
                   (buffer-local-value 'quit-flag (current-buffer)))",
        )
        .expect("F4 readers");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &vals),
        "(t t t)",
        "F4: default-value, default-toplevel-value, and buffer-local-value must see pending C-g"
    );
    assert!(
        ctx.quit_requested.is_requested(),
        "F4: readers must not consume pending C-g"
    );

    // Variable watcher sees projected `t` before `(setq quit-flag nil)` takes effect,
    // matching GNU `((quit-flag nil set nil t))`.
    let watcher_out = ctx
        .eval_str(
            r#"(let ((events nil))
                 (let ((w (lambda (sym newval op where)
                            (setq events (cons (list sym newval op where quit-flag) events)))))
                   (add-variable-watcher 'quit-flag w)
                   (unwind-protect
                       (setq quit-flag nil)
                     (remove-variable-watcher 'quit-flag w)))
                 (nreverse events))"#,
        )
        .expect("watcher on quit-flag");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &watcher_out),
        "((quit-flag nil set nil t))",
        "watcher must observe projected t before setq nil clears it"
    );
    assert!(!ctx.quit_requested.is_requested());
}

#[test]
fn f8_discard_specpdl_recovery_preserves_pending_quit_request() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.set_inhibit_quit_value(Value::T);
    let mark = ctx.specpdl.len();
    ctx.specbind_resolved(ctx.quit_flag_symbol, Value::NIL)
        .expect("specbind quit-flag nil");
    ctx.quit_requested.request();
    // Panic-recovery / discard_specpdl must restore the raw binding without
    // erasing a pending cross-thread QuitRequest.
    ctx.discard_specpdl_to(mark);
    assert!(
        ctx.quit_requested.is_requested(),
        "F8: discard_specpdl_to must not lose a pending QuitRequest"
    );
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
}

/// Verify F1, F2, F4, F8, and `(let ((quit-flag nil)) ...)` on an admitted
/// Green World where `quit-flag` is wrapped in a `ThreadProjectionDescriptor`
/// and `let`-bindings live in the owner's slab.
#[test]
fn f1_f2_f4_f8_hold_on_admitted_thread_projected_world() {
    let mut ctx = crate::emacs_core::eval::Context::new_with_threading(
        crate::emacs_core::eval::ThreadingMode::Green,
        crate::test_utils::unit_runtime(),
    );
    ctx.admit_threads().expect("admit_threads");
    assert!(
        ctx.raw_quit_flag_value().is_nil(),
        "admit_threads must keep raw quit_flag nil (never #<unbound>)"
    );
    ctx.set_inhibit_quit_value(Value::T);

    // F4 on projected World: default-value, default-toplevel-value, buffer-local-value.
    ctx.quit_requested.request();
    let vals = ctx
        .eval_str(
            "(list (default-value 'quit-flag)
                   (default-toplevel-value 'quit-flag)
                   (buffer-local-value 'quit-flag (current-buffer)))",
        )
        .expect("F4 projected readers");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &vals),
        "(t t t)"
    );
    assert!(ctx.quit_requested.is_requested());

    // F1 on projected World: unwind-protect cleanup suspends and restores pending C-g.
    let f1 = ctx
        .eval_str(
            r#"(let ((log nil))
                 (condition-case nil
                     (unwind-protect
                         (error "x")
                       (let ((inhibit-quit nil))
                         (setq log (cons 'a log))
                         (setq log (cons 'b log))))
                   (error (setq log (cons 'e log))))
                 (list (nreverse log) quit-flag))"#,
        )
        .expect("F1 projected unwind-protect");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &f1),
        "((a b e) t)"
    );
    assert!(
        ctx.raw_quit_flag_value().is_nil() || !ctx.quit_requested.is_requested(),
        "F1 projected: never stored in both raw mirror and pending"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // Projected `(let ((quit-flag nil)) ...)` hides outer pending C-g inside the
    // slab binding and restores outer `t` on unbind.
    ctx.quit_requested.request();
    let inner = ctx
        .eval_str("(let ((quit-flag nil)) (list quit-flag (default-value 'quit-flag)))")
        .expect("projected let quit-flag nil");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &inner),
        "(nil nil)"
    );
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // Projected C-g arriving INSIDE `(let ((quit-flag nil)) ...)` is visible via
    // slab read AND survives unbind once.
    let mark = ctx.specpdl.len();
    ctx.specbind_resolved(ctx.quit_flag_symbol, Value::NIL)
        .expect("projected specbind quit-flag nil");
    ctx.quit_requested.request();
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    assert_eq!(
        ctx.eval_str("(default-value 'quit-flag)").unwrap(),
        Value::T
    );
    ctx.unbind_to(mark);
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    assert!(
        ctx.raw_quit_flag_value().is_nil() || !ctx.quit_requested.is_requested(),
        "F2 projected: never stored in both raw mirror and pending"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // F8 on projected World: discard_specpdl_to preserves pending QuitRequest.
    let mark = ctx.specpdl.len();
    ctx.specbind_resolved(ctx.quit_flag_symbol, Value::NIL)
        .expect("projected specbind for F8");
    ctx.quit_requested.request();
    ctx.discard_specpdl_to(mark);
    assert!(ctx.quit_requested.is_requested());
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
}

/// #18052 S1: >16 concurrent suspended owners MUST NOT hit any fixed table cap
/// or silently drop suspension for the 17th+ owner (unified `Context::quit_suspensions`,
/// r8 R1+N2).
#[test]
fn s1_more_than_16_concurrent_suspended_owners_never_drop() {
    use std::sync::{Arc, Barrier};

    const OWNERS: usize = 24;
    let barrier = Arc::new(Barrier::new(OWNERS));
    let mut handles = Vec::with_capacity(OWNERS);
    for idx in 0..OWNERS {
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
            ctx.setup_thread_locals();
            ctx.set_inhibit_quit_value(Value::T);
            ctx.quit_requested.request();
            let id = ctx
                .suspend_quit_state(true, true)
                .expect("owner must suspend its owned press");
            // Wait until all 24 owners are simultaneously suspended.
            barrier.wait();
            assert_eq!(
                ctx.quit_requested.owned_pending(),
                0,
                "owner #{idx} must observe 0 owned presses while suspended"
            );
            // A brand-new press on this owner counts strictly as 1 (S2).
            ctx.quit_requested.request();
            assert_eq!(
                ctx.quit_requested.owned_pending(),
                1,
                "owner #{idx} new press during suspension must count as 1, not 2"
            );
            // Unwrapping via `restore_let_quit_suspension` restores the suspended press.
            ctx.restore_let_quit_suspension(id);
            assert_eq!(ctx.quit_requested.owned_pending(), 2);
            assert_eq!(ctx.quit_requested.take_count(), 2);
            neovm_value::quit::clear_quit_requested_tls();
        }));
    }
    for h in handles {
        h.join().expect("S1 owner thread join");
    }
}

/// #18052 S1: a suspended owner `Context` parked on carrier 1 and resumed on
/// carrier 2 MUST keep its suspended quit state without leaking any OS-thread
/// slot, and a brand-new press on carrier 2 counts strictly as 1.
#[test]
fn s1_suspended_context_resumed_on_different_carrier_preserves_epoch() {
    use neovm_value::quit::quit_pending;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.quit_requested.request();
    let id = ctx
        .suspend_quit_state(true, true)
        .expect("carrier 1 must suspend press");

    // Carrier 1 sees suspended quit as nil and stays on fast path.
    assert!(!quit_pending(), "carrier 1 must see suspended quit as nil");
    assert!(ctx.maybe_quit_hot_ok());
    crate::emacs_core::eval::park_carrier_tls();

    let req_for_c2 = ctx.quit_requested.clone();
    std::thread::spawn(move || {
        let mut ctx2 = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        ctx2.quit_requested = req_for_c2.clone();
        ctx2.setup_thread_locals();
        assert!(
            !quit_pending(),
            "carrier 2 TLS projection must still suppress suspended press"
        );
        // Brand-new C-g on carrier 2 becomes visible and counts strictly as 1.
        req_for_c2.request();
        assert!(quit_pending(), "new press on carrier 2 must become visible");
        assert_eq!(req_for_c2.owned_pending(), 1);
        crate::emacs_core::eval::park_carrier_tls();
    })
    .join()
    .expect("carrier 2 join");

    ctx.setup_thread_locals();
    ctx.restore_let_quit_suspension(id);
    assert_eq!(ctx.quit_requested.take_count(), 2);
    crate::emacs_core::eval::park_carrier_tls();
}

/// #18052 S2: a brand-new `C-g` landing during an `unwind-protect` cleanup
/// while the outer `C-g` is suspended MUST count strictly as 1 (NOT 2):
/// `force_quit_count == 1` under `inhibit-quit = nil`, and 2 presses under
/// `inhibit-quit = t` do NOT trigger the 3-press force-quit rule.
#[test]
fn s2_new_cg_during_unwind_cleanup_counts_as_one_not_two() {
    use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
    use std::sync::Mutex;

    static S2_BRIDGE: Mutex<Option<neovm_value::quit::QuitRequest>> = Mutex::new(None);
    static S2_FQC: Mutex<Vec<u32>> = Mutex::new(Vec::new());

    fn s2_raise_cg(
        _ctx: &mut crate::emacs_core::eval::Context,
        _args: Vec<Value>,
    ) -> neovm_value::error::EvalResult {
        if let Some(req) = S2_BRIDGE.lock().unwrap().as_ref() {
            req.request();
        }
        Ok(Value::NIL)
    }

    fn s2_record_fqc(
        ctx: &mut crate::emacs_core::eval::Context,
        _args: Vec<Value>,
    ) -> neovm_value::error::EvalResult {
        S2_FQC
            .lock()
            .unwrap()
            .push(ctx.quit_requested.force_quit_count_for_test());
        Ok(Value::NIL)
    }

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let bridge = ctx.quit_requested.clone();
    *S2_BRIDGE.lock().unwrap() = Some(bridge.clone());
    S2_FQC.lock().unwrap().clear();
    ctx.register_subr(SubrSpec::new(
        "neomacs--s2-raise-cg",
        NativeFn::ContextVec(s2_raise_cg),
        SubrArity::new(0, Some(0)),
    ));
    ctx.register_subr(SubrSpec::new(
        "neomacs--s2-record-fqc",
        NativeFn::ContextVec(s2_record_fqc),
        SubrArity::new(0, Some(0)),
    ));

    // Case 1: inhibit-quit = nil inside cleanup, 1 new C-g during cleanup ->
    // signals quit with force_quit_count == 1 (NOT 2!). If cleanup catches it
    // and returns normally, GNU eval.c:3960 restores the outer suspended C-g.
    ctx.set_inhibit_quit_value(Value::T);
    bridge.request();
    let res = ctx
        .eval_str(
            r#"(let ((seen nil))
                 (unwind-protect
                     nil
                   (let ((inhibit-quit nil))
                     (setq seen (cons quit-flag seen))
                     (condition-case nil
                         (progn
                           (let ((inhibit-quit t))
                             (neomacs--s2-raise-cg)
                             (setq seen (cons quit-flag seen)))
                           (while t))
                       (quit
                        (neomacs--s2-record-fqc)
                        (setq seen (cons 'caught seen))))))
                 (list (nreverse seen) quit-flag))"#,
        )
        .expect("S2 caught quit in cleanup");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &res),
        "((nil t caught) t)",
        "S2: cleanup sees nil before 2nd C-g, t after, catches quit, and restores outer C-g"
    );
    assert_eq!(
        *S2_FQC.lock().unwrap(),
        vec![1],
        "S2: new C-g during suspended cleanup MUST set force_quit_count == 1, not 2"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();
    assert!(!bridge.is_requested());

    // Case 2: inhibit-quit = t inside cleanup, 2 new C-g presses during cleanup
    // (3 total in cell including outer suspended press) MUST NOT trip the
    // non-TTY 3-press force-quit rule (effective_presses == 2 < 3).
    ctx.set_inhibit_quit_value(Value::T);
    bridge.request();
    let res2 = ctx
        .eval_str(
            r#"(let ((out nil))
                 (unwind-protect
                     nil
                   (neomacs--s2-raise-cg)
                   (neomacs--s2-raise-cg)
                   (setq out (list inhibit-quit quit-flag)))
                 out)"#,
        )
        .expect("S2 2 presses under inhibit-quit = t during cleanup must not force-quit");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &res2),
        "(t t)",
        "S2: 2 new presses during suspended cleanup must keep inhibit-quit = t"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();
    assert!(!bridge.is_requested());
    *S2_BRIDGE.lock().unwrap() = None;
}

/// #18052 N1: JIT inline varbind (`NEOVM_JIT_INLINE_VARS=bind|all`) MUST refuse
/// `quit-flag` so `(let ((quit-flag nil)) quit-flag)` clears pending
/// `QuitRequest` and reads `nil` (not `t`).
#[cfg(feature = "jit")]
#[test]
fn n1_jit_inline_varbind_refuses_quit_flag_and_clears_pending_request() {
    let qf = neovm_value::intern::intern("quit-flag");
    assert!(
        crate::emacs_core::jit::compile::inline_vars::is_quit_flag_symbol(qf),
        "N1: is_quit_flag_symbol must recognize quit-flag"
    );
    assert!(
        crate::emacs_core::jit::compile::inline_vars::bind_site(qf.to_raw()).is_none(),
        "N1: JIT inline bind_site must refuse quit-flag"
    );
    assert!(
        crate::emacs_core::jit::compile::inline_vars::set_site(qf.to_raw()).is_none(),
        "N1: JIT inline set_site must refuse quit-flag"
    );

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.set_inhibit_quit_value(Value::T);
    // Bytecode for `(lambda () (let ((quit-flag nil)) quit-flag))`:
    //   193 = constant 1 (nil), 24 = varbind 0 (quit-flag),
    //   8   = varref 0 (quit-flag), 41 = unbind 1, 135 = return.
    let fn_val = ctx
        .eval_str("(make-byte-code 0 (unibyte-string 193 24 8 41 135) [quit-flag nil] 2)")
        .expect("make-byte-code");
    // Warm past JIT compilation threshold so the JIT-compiled path runs too.
    for _ in 0..200 {
        let got = ctx.apply(fn_val, vec![]).expect("warm compiled bind");
        assert_eq!(got, Value::NIL);
    }
    ctx.quit_requested.request();
    let got = ctx.apply(fn_val, vec![]).expect("call compiled bind");
    assert_eq!(
        got,
        Value::NIL,
        "N1: JIT-compiled (let ((quit-flag nil)) quit-flag) must read nil"
    );
    assert_eq!(
        ctx.eval_str("quit-flag").unwrap(),
        Value::T,
        "N1: outer quit-flag must restore to t on unbind"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();
}

/// #18052 N2: owner-slab `default-value` respects `UnwindQuitScope` suspension,
/// `buffer-local-value` projects owner-slab default, and `make-local-variable`
/// on `quit-flag` projects `t` in the current buffer.
#[test]
fn n2_owner_slab_default_and_make_local_variable_quit_flag_project_and_respect_unwind_suspend() {
    let mut ctx = crate::emacs_core::eval::Context::new_with_threading(
        crate::emacs_core::eval::ThreadingMode::Green,
        crate::test_utils::unit_runtime(),
    );
    ctx.admit_threads().expect("admit_threads");
    ctx.set_inhibit_quit_value(Value::T);

    // 1. Inside unwind-protect cleanup on an admitted thread-projected World,
    //    `(default-value 'quit-flag)` and `(buffer-local-value 'quit-flag (current-buffer))`
    //    must both respect the owner's unwind suspension and read `nil`, then
    //    restore to `t` after cleanup exits.
    ctx.quit_requested.request();
    let res = ctx
        .eval_str(
            r#"(let ((inside nil))
                 (unwind-protect
                     nil
                   (setq inside (list (default-value 'quit-flag)
                                      (buffer-local-value 'quit-flag (current-buffer)))))
                 (list inside
                       (default-value 'quit-flag)
                       (buffer-local-value 'quit-flag (current-buffer))))"#,
        )
        .expect("N2 unwind-suspend owner-slab reads");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &res),
        "((nil nil) t t)",
        "N2: owner-slab default-value and buffer-local-value must respect unwind suspension"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // 2. `(make-local-variable 'quit-flag)` localizes `quit-flag` in current
    //    buffer; pending C-g must still project as `t` via both `quit-flag` and
    //    `(buffer-local-value 'quit-flag (current-buffer))` while a non-current
    //    buffer with its own local `nil` reads `nil`.
    let res2 = ctx
        .eval_str(
            r#"(let ((b1 (get-buffer-create "*n2-qf-1*"))
                     (b2 (get-buffer-create "*n2-qf-2*")))
                 (save-current-buffer
                   (set-buffer b1)
                   (make-local-variable 'quit-flag)
                   (setq quit-flag nil))
                 (save-current-buffer
                   (set-buffer b2)
                   (make-local-variable 'quit-flag)
                   (setq quit-flag nil))
                 (set-buffer b1)
                 t)"#,
        )
        .expect("N2 setup buffers");
    assert_eq!(res2, Value::T);
    ctx.quit_requested.request();
    let localized = ctx
        .eval_str(
            r#"(list quit-flag
                     (buffer-local-value 'quit-flag (get-buffer "*n2-qf-1*"))
                     (buffer-local-value 'quit-flag (get-buffer "*n2-qf-2*")))"#,
        )
        .expect("N2 localized quit-flag reads");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &localized),
        "(t t nil)",
        "N2: localized quit-flag must project t in current buffer and nil in inactive buffer"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();
}

/// #18052 SF3: `claim_pending_quit_for_idle_reader` must clear
/// `idle_in_read_char` BEFORE calling `record_quit_interrupts` so a double
/// `C-g` on a controlling TTY (whose emergency escape runs `auto-save-hook` /
/// abort Lisp) never executes `eval_sub`/`apply` while marked idle (which
/// panics on S4's `debug_assert!(!self.quit_requested.is_idle_in_read_char())`
/// in debug/test builds).
#[test]
fn sf3_double_cg_tty_claim_runs_emergency_lisp_with_idle_cleared() {
    use std::sync::atomic::{AtomicBool, Ordering};

    static HOOK_RAN: AtomicBool = AtomicBool::new(false);
    static SAW_IDLE: AtomicBool = AtomicBool::new(true);

    fn emergency_lisp_hook(ctx: &mut crate::emacs_core::eval::Context) -> bool {
        SAW_IDLE.store(ctx.quit_requested.is_idle_in_read_char(), Ordering::SeqCst);
        let saved = ctx.quit_flag_value();
        ctx.overwrite_owned_quit_flag(Value::NIL);
        let val = ctx
            .eval_str("(+ 1 2)")
            .expect("SF3: eval_sub inside emergency hook must not panic on idle debug_assert");
        assert_eq!(val, Value::fixnum(3));
        let applied = ctx
            .apply(Value::symbol("+"), vec![Value::fixnum(4), Value::fixnum(5)])
            .expect("SF3: apply inside emergency hook must not panic on idle debug_assert");
        assert_eq!(applied, Value::fixnum(9));
        ctx.overwrite_owned_quit_flag(saved);
        HOOK_RAN.store(true, Ordering::SeqCst);
        true
    }

    HOOK_RAN.store(false, Ordering::SeqCst);
    SAW_IDLE.store(true, Ordering::SeqCst);
    crate::test_utils::with_unit_tty_emergency_escape_hook(emergency_lisp_hook, || {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        ctx.quit_requested.request_n(2);
        ctx.claim_pending_quit_for_idle_reader()
            .expect("claim_pending_quit_for_idle_reader with 2 presses");
        assert!(
            HOOK_RAN.load(Ordering::SeqCst),
            "SF3: controlling-TTY emergency escape hook must run on >= 2 claimed presses"
        );
        assert!(
            !SAW_IDLE.load(Ordering::SeqCst),
            "SF3: Main must NOT be marked idle_in_read_char while emergency Lisp runs"
        );
    });
}

/// #18052 r5 (`force_quit_count` press-time rule, GNU `keyboard.c:12715-12719`):
/// `force_quit_count` is computed at press time (`NILP(Vquit_flag) ? 1 : n + 1`),
/// never accumulated on top of a stale count >= 3 after `quit-flag` was cleared
/// to `nil` (including via raw `nil` or `process_quit_flag`), so triple-`C-g`
/// escape always recovers cleanly.
#[test]
fn nit2_setq_quit_flag_t_in_cleanup_preserves_force_quit_count() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.set_inhibit_quit_value(Value::T);

    // 1. Prime a stale force_quit_count == 3 via a prior triple-C-g burst, then
    //    clear quit-flag to nil (like process_quit_flag / (setq quit-flag nil)).
    ctx.quit_requested.request_n(3);
    assert!(
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .is_err(),
        "prior triple-C-g must signal quit"
    );
    assert!(ctx.raw_quit_flag_value().is_nil());
    assert_eq!(
        ctx.quit_requested.force_quit_count_for_test(),
        3,
        "GNU never resets force_quit_count on quit-flag = nil"
    );

    // 2. Under inhibit-quit = t, 1st C-g arrives while raw quit-flag is nil
    //    (suspended by unwind-protect), and cleanup runs `(setq quit-flag t)`.
    //    GNU press-time rule MUST compute force_quit_count == 1 (NOT stale 3+1=4!).
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();
    ctx.eval_str("(unwind-protect nil (setq quit-flag t))")
        .expect("cleanup sets quit-flag t");
    assert_eq!(ctx.raw_quit_flag_value(), Value::T);
    assert_eq!(
        ctx.quit_requested.force_quit_count_for_test(),
        1,
        "press-time rule must compute 1 (not stale 3+1=4) after raw quit-flag was nil"
    );

    // 3. Two more C-g presses MUST reach count == 3 and clear inhibit-quit!
    ctx.quit_requested.request();
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("2nd C-g under inhibit-quit must not clear inhibit-quit");
    assert!(ctx.inhibit_quit.is_truthy());

    ctx.quit_requested.request();
    assert!(
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .is_err(),
        "3rd C-g must hit force_quit_count == 3 and break out of inhibit-quit"
    );
    assert!(ctx.inhibit_quit.is_nil());
}

/// #18052 r5 Finding C: on a controlling TTY under `inhibit-quit = t`, a single
/// `C-g` followed by a rejected-menu overwrite (`Vquit_flag = Qt; maybe_quit ()`,
/// GNU `keyboard.c:11929-11933`) MUST overwrite the pending 1st press via
/// `overwrite_owned_quit_flag(Value::T)` so `maybe_quit()` does NOT misread the
/// same 1st press as a 2nd `C-g` and trigger controlling-TTY emergency escape.
/// (The end-to-end `keyboard.rs::read_key_sequence_with_options` path is
/// additionally covered in `worker_input_test::r6_c1_real_read_key_sequence_rejected_menu_overwrites_owned_cg`
/// and the attested GNU 31.1 PTY TUI test `controlling_tty_cg_then_rejected_menu_under_inhibit_quit_does_not_escape_like_gnu`.)
#[test]
fn r5_c1_tty_cg_then_rejected_menu_under_inhibit_quit_does_not_escape() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static ESCAPE_CALLS: AtomicUsize = AtomicUsize::new(0);
    ESCAPE_CALLS.store(0, Ordering::SeqCst);

    fn count_escape(_ctx: &mut crate::emacs_core::eval::Context) -> bool {
        ESCAPE_CALLS.fetch_add(1, Ordering::SeqCst);
        true
    }

    crate::test_utils::with_unit_tty_emergency_escape_hook(count_escape, || {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        ctx.setup_thread_locals();
        ctx.set_inhibit_quit_value(Value::T);

        // 1st C-g lands while inhibit-quit = t (remains undrained in QuitRequest).
        ctx.quit_requested.request();
        assert_eq!(ctx.quit_requested.owned_pending(), 1);
        assert!(ctx.raw_quit_flag_value().is_nil());

        // Rejected-menu overwrite (`keyboard.rs:4358-4359`): overwrites Main's
        // pending press with raw `t` and polls `maybe_quit()`.
        ctx.overwrite_owned_quit_flag(Value::T);
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .expect("rejected menu under inhibit-quit must not signal");

        assert_eq!(
            ESCAPE_CALLS.load(Ordering::SeqCst),
            0,
            "C1: C-g + rejected menu under inhibit-quit must NOT trigger TTY 2nd-C-g emergency escape"
        );
        assert_eq!(
            ctx.quit_requested.observe().pending,
            0,
            "C1: rejected menu overwrite must consume Main's undrained 1st press"
        );
        assert_eq!(ctx.raw_quit_flag_value(), Value::T);
        assert_eq!(ctx.quit_requested.force_quit_count_for_test(), 1);

        // A genuine 2nd C-g afterwards DOES trigger TTY emergency escape.
        ctx.quit_requested.request();
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .expect("TTY emergency escape continues under inhibit-quit");
        assert_eq!(
            ESCAPE_CALLS.load(Ordering::SeqCst),
            1,
            "C1: genuine 2nd C-g after rejected menu must still trigger TTY emergency escape"
        );
    });
}

/// #18052 r5/r6 Finding C2: `throw-on-input` (`Vquit_flag = Vthrow_on_input`, GNU
/// `keyboard.c:3869-3871`) on single-thread Main MUST unconditionally overwrite
/// both an undrained `C-g` press AND an existing non-nil raw `quit-flag` so no
/// stale `C-g` survives the throw. Covers both `note_queued_user_signal_for_throw_on_input`
/// and `poll_pending_input_for_throw_on_input`.
#[test]
fn r5_c2_throw_on_input_overwrites_main_owned_cg_press() {
    // Part 1: `note_queued_user_signal_for_throw_on_input` overwrites undrained C-g.
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 1);

    let tag = Value::symbol("r5-c2-input-tag");
    ctx.assign("throw-on-input", tag);
    ctx.note_queued_user_signal_for_throw_on_input();

    assert_eq!(ctx.raw_quit_flag_value(), tag);
    assert_eq!(ctx.quit_requested.observe().pending, 0);

    // Part 2 (r6): `note_queued_user_signal_for_throw_on_input` also unconditionally
    // overwrites an existing non-nil raw `quit-flag` (GNU `keyboard.c:3869-3871`).
    ctx.overwrite_owned_quit_flag(Value::T);
    let tag2 = Value::symbol("r6-c2-overwrite-raw-tag");
    ctx.assign("throw-on-input", tag2);
    ctx.note_queued_user_signal_for_throw_on_input();
    assert_eq!(
        ctx.raw_quit_flag_value(),
        tag2,
        "r6 C2: note_queued_user_signal must unconditionally overwrite non-nil raw quit-flag like GNU"
    );

    ctx.set_inhibit_quit_value(Value::NIL);
    let flow = ctx
        .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect_err("maybe_quit must throw throw-on-input tag");
    assert!(matches!(
        flow.kind(),
        neovm_value::error::FlowRef::Throw { .. }
    ));
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("C2: old C-g press must NOT survive throw-on-input and quit later");
    assert_eq!(ctx.quit_requested.observe().pending, 0);

    // Part 3 (r6): `poll_pending_input_for_throw_on_input` (`eval/command_loop.rs:4304`)
    // overwrites Main's undrained C-g press when frontend input arrives.
    ctx.noninteractive = false;
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 1);
    let tag3 = Value::symbol("r6-c2-poll-input-tag");
    ctx.assign("throw-on-input", tag3);
    ctx.command_loop.keyboard.pending_input_events.push_back(
        crate::emacs_core::eval::keyboard::InputEvent::KeyPress {
            key: crate::emacs_core::eval::keyboard::KeyEvent::char('a'),
            emacs_frame_id: 0,
        },
    );
    ctx.poll_pending_input_for_throw_on_input()
        .expect("poll_pending_input_for_throw_on_input");
    assert_eq!(ctx.raw_quit_flag_value(), tag3);
    assert_eq!(
        ctx.quit_requested.observe().pending,
        0,
        "r6 C2: poll_pending_input_for_throw_on_input must consume Main's pending C-g press"
    );
    while ctx
        .command_loop
        .keyboard
        .pending_input_events
        .pop_visible_front()
        .is_some()
    {}
}

/// #18052 r6 BLOCKER F1: `quit::quit_pending()` MUST mirror GNU `maybe_quit()`'s
/// condition (`owned_pending != 0` AND (`!inhibit_quit` OR triple-`C-g` break)),
/// so regex/DFA/short_literal/CCL polls NEVER abort matches under `inhibit-quit = t`
/// after 1 or 2 `C-g` presses (including inside timers/filters).
#[test]
fn r6_f1_quit_pending_respects_inhibit_quit_and_regex_matches() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();

    // 1. Under inhibit-quit = t, 1 or 2 C-g presses MUST make quit_pending() == false,
    //    and backtracking string-match + re-search-forward MUST succeed like GNU.
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();
    assert!(
        !neovm_value::quit::quit_pending(),
        "F1: 1 C-g under inhibit-quit = t must keep quit_pending() == false (Context-derived)"
    );
    assert!(
        !ctx.quit_pending(),
        "F1: Context::quit_pending() must also be false under inhibit-quit = t"
    );
    let m1 = ctx
        .eval_str(r#"(string-match "\\(?:a\\|b\\)*c" "ababc")"#)
        .expect("F1: backtracking string-match must succeed under inhibit-quit with pending C-g");
    assert_eq!(m1, Value::fixnum(0));

    let m2 = ctx
        .eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "xxababc")
                 (goto-char (point-min))
                 (re-search-forward "\\(?:a\\|b\\)*c" nil t))"#,
        )
        .expect("F1: re-search-forward must succeed under inhibit-quit with pending C-g");
    assert_eq!(m2, Value::fixnum(8));

    // 2nd C-g under inhibit-quit = t still keeps quit_pending() == false.
    ctx.quit_requested.request();
    assert!(
        !neovm_value::quit::quit_pending(),
        "F1: 2 C-g under inhibit-quit = t must keep quit_pending() == false"
    );
    let m3 = ctx
        .eval_str(r#"(string-match "\\(?:a\\|b\\)*c" "ababc")"#)
        .expect("F1: string-match must still succeed after 2 C-g under inhibit-quit");
    assert_eq!(m3, Value::fixnum(0));

    // 3rd C-g breaks inhibit-quit: quit_pending() becomes true so regex aborts and maybe_quit quits.
    ctx.quit_requested.request();
    assert!(
        neovm_value::quit::quit_pending(),
        "F1: 3rd C-g must make quit_pending() == true so runaway regex can break out of inhibit-quit"
    );
    assert!(
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .is_err()
    );
    assert!(!ctx.is_inhibit_quit_live());

    // 2. When inhibit-quit is nil, a single C-g makes quit_pending() == true immediately.
    ctx.quit_requested.request();
    assert!(
        neovm_value::quit::quit_pending(),
        "F1: 1 C-g with inhibit-quit = nil must make quit_pending() == true"
    );
    assert!(ctx.quit_pending());
    ctx.overwrite_owned_quit_flag(Value::NIL);
    assert!(!neovm_value::quit::quit_pending());

    // 3. Dynamic `(let ((inhibit-quit t)) ...)` and unwind restore keep live read accurate.
    ctx.eval_str(
        r#"(let ((inhibit-quit t))
             (string-match "\\(?:a\\|b\\)*c" "ababc"))"#,
    )
    .expect("let inhibit-quit");
    assert!(!ctx.is_inhibit_quit_live());
}

/// #18052 r7 BLOCKER R1: ONE unified `QuitSuspensionStack` shared by BOTH
/// outer `let` (`specbind_owner`) and `UnwindQuitScope` prevents out-of-order
/// handle restoration across normal, `throw`, and `signal` exits out of
/// `(let ((quit-flag nil)) <C-g>)` when a pre-`let` `C-g` press was suspended.
#[test]
fn r7_r1_outer_let_plus_inner_cg_normal_throw_signal_preserves_press_1() {
    for mode in ["normal", "throw", "signal"] {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        ctx.setup_thread_locals();
        ctx.admit_threads().expect("admit multi-owner projections");
        ctx.set_inhibit_quit_value(Value::T);

        // Press 1 lands before outer `(let ((quit-flag nil)) ...)`.
        ctx.quit_requested.request();
        assert_eq!(ctx.quit_requested.owned_pending(), 1);

        // Install a tiny helper that injects press 2 inside the `let` body.
        let req_clone = ctx.quit_requested.clone();
        // Drive the exact sequence via Rust + Lisp eval:
        // Enter outer `let` -> inject press 2 -> exit via normal / throw / signal.
        // We simulate press 2 arriving inside the `let` by calling a defun/subr
        // or by using `condition-case`/`catch` around a manual `specbind` + `unbind_to`.
        let count = ctx.specpdl.len();
        ctx.try_specbind(ctx.quit_flag_symbol, Value::NIL)
            .expect("outer let bind of quit-flag");
        assert!(
            ctx.quit_flag_value().is_nil(),
            "R1 ({mode}): inside outer let, quit-flag must read nil"
        );
        // Press 2 lands while inside outer `let`.
        req_clone.request();
        assert_eq!(
            ctx.quit_requested.owned_pending(),
            1,
            "R1 ({mode}): press 2 inside outer let must be owned (1)"
        );
        assert_eq!(ctx.quit_flag_value(), Value::T);

        match mode {
            "normal" => {
                ctx.unbind_to(count);
            }
            "throw" => {
                let res = ctx.unbind_suffix_suspending_quit(
                    count,
                    Err(neovm_value::error::Flow::throw(
                        Value::symbol("r1-tag"),
                        Value::symbol("ok"),
                    )),
                );
                assert!(res.is_err());
            }
            "signal" => {
                let res = ctx.unbind_suffix_suspending_quit(
                    count,
                    Err(neovm_value::error::signal(
                        "error",
                        vec![Value::string("r1-boom")],
                    )),
                );
                assert!(res.is_err());
            }
            _ => unreachable!(),
        }

        // After exit: dead let suspension MUST NOT remain in `quit_suspensions`!
        // Press 1 must be visible (`quit-flag == t`, `owned_pending == 1`),
        // press 2 dropped and counted (`force_quit_count == 1`).
        assert_eq!(
            ctx.quit_flag_value(),
            Value::T,
            "R1 ({mode}): quit-flag must be t after exiting let (matching GNU eval.c:3940-3962)"
        );
        assert_eq!(
            ctx.quit_requested.owned_pending(),
            1,
            "R1 ({mode}): press 1 must remain owned after press 2 dropped"
        );
        assert_eq!(
            ctx.quit_requested.force_quit_count_for_test(),
            1,
            "R1 ({mode}): dropped press 2 must be accounted in force_quit_count"
        );
    }
}

/// #18052 r7 MAJOR R2: `maybe_quit_slow` and `quit::quit_pending()` share ONE
/// decision function (`decide_pending_quit`). On a controlling TTY under
/// `inhibit-quit = t`, 3 `C-g` presses (or raw `quit-flag = t` + fqc+pending>=3)
/// take `ControllingTtyEmergencyEscape`, so regex/search finishes and returns
/// the match instead of falsely aborting to `nil`.
#[test]
fn r7_r2_tty_emergency_escape_3cg_during_regex_completes_match() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static ESCAPE_CALLS: AtomicUsize = AtomicUsize::new(0);
    ESCAPE_CALLS.store(0, Ordering::SeqCst);
    fn count_escape(_ctx: &mut crate::emacs_core::eval::Context) -> bool {
        ESCAPE_CALLS.fetch_add(1, Ordering::SeqCst);
        true
    }

    crate::test_utils::with_unit_tty_emergency_escape_hook(count_escape, || {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        ctx.setup_thread_locals();
        ctx.set_inhibit_quit_value(Value::T);

        // Case 1: 3 pending presses with raw quit-flag = nil on a controlling TTY.
        ctx.quit_requested.request_n(3);
        assert_eq!(
            ctx.decide_pending_quit_now(),
            neovm_value::quit::QuitPollDecision::ControllingTtyEmergencyEscape,
            "R2: controlling TTY 3 C-g must take ControllingTtyEmergencyEscape, not DrainAndSignal"
        );
        // Outside a retryable leaf (e.g. fontset/resolve_font_definition),
        // `quit_pending()` returns false on ControllingTtyEmergencyEscape.
        assert!(
            !neovm_value::quit::quit_pending(),
            "R2: non-retryable quit_pending() must return false on ControllingTtyEmergencyEscape"
        );
        let m1 = ctx
            .eval_str(
                r#"(progn
                     (erase-buffer)
                     (insert "xxababc")
                     (goto-char (point-min))
                     (re-search-forward "\\(?:a\\|b\\)*c" nil t))"#,
            )
            .expect("R2: re-search-forward must complete match under TTY emergency escape");
        assert_eq!(
            m1,
            Value::fixnum(8),
            "R2: regex search must return the match position, not nil"
        );
        assert!(
            ESCAPE_CALLS.load(Ordering::SeqCst) >= 1,
            "R2: maybe_quit after search must have run the controlling-TTY emergency escape hook"
        );

        // Case 2: raw quit-flag already `t`, fqc = 1, + 2 more presses (fqc + pending == 3).
        ctx.overwrite_owned_quit_flag(Value::NIL);
        ESCAPE_CALLS.store(0, Ordering::SeqCst);
        ctx.quit_requested.request();
        ctx.overwrite_owned_quit_flag(Value::T);
        assert_eq!(ctx.quit_requested.force_quit_count_for_test(), 1);
        ctx.quit_requested.request_n(2);
        assert_eq!(
            ctx.decide_pending_quit_now(),
            neovm_value::quit::QuitPollDecision::ControllingTtyEmergencyEscape
        );
        assert!(!neovm_value::quit::quit_pending());
        let m2 = ctx
            .eval_str(r#"(string-match "\\(?:a\\|b\\)*c" "ababc")"#)
            .expect("R2: string-match with raw quit-flag=t + 2 C-g on TTY must complete match");
        assert_eq!(m2, Value::fixnum(0));
        assert!(ESCAPE_CALLS.load(Ordering::SeqCst) >= 1);
    });
}

/// #18052 r7 R4: `inhibit-quit` is read LIVE through the variable system (no
/// stale mirror), covering buffer switches with buffer-local `inhibit-quit`,
/// `kill-local-variable`, and `makunbound` (GNU `Qunbound` is non-nil).
#[test]
fn r7_r4_live_inhibit_quit_buffer_local_kill_local_makunbound() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();

    // 1. Buffer-local `inhibit-quit = t` in buffer B must inhibit quit inside B
    //    and MUST NOT leak into buffer A after switching buffers (GNU `buffer.c:2375-2391`).
    ctx.eval_str(
        r#"(let ((tmp (get-buffer-create " *r7-r4-tmp*")))
             (set-buffer tmp)
             (make-local-variable 'inhibit-quit)
             (setq inhibit-quit t))"#,
    )
    .expect("setup buffer-local inhibit-quit in tmp buffer");
    assert!(
        ctx.is_inhibit_quit_live(),
        "R4: inside buffer with buffer-local inhibit-quit=t, live inhibit-quit must be t"
    );
    ctx.quit_requested.request();
    assert!(!ctx.quit_pending());
    let m = ctx
        .eval_str(r#"(string-match "\\(?:a\\|b\\)*c" "ababc")"#)
        .expect("R4: string-match inside buffer-local inhibit-quit=t must NOT quit on 1 C-g");
    assert_eq!(m, Value::fixnum(0));
    ctx.overwrite_owned_quit_flag(Value::NIL);

    ctx.eval_str(r#"(set-buffer "*scratch*")"#)
        .expect("switch back to *scratch*");
    assert!(
        !ctx.is_inhibit_quit_live(),
        "R4: after switching back from buffer with buffer-local inhibit-quit=t, live inhibit-quit must be nil"
    );
    ctx.quit_requested.request();
    assert!(
        ctx.quit_pending(),
        "R4: C-g in original buffer must signal immediately"
    );
    let err = ctx
        .eval_str(r#"(string-match "\\(?:a\\|b\\)*c" "ababc")"#)
        .expect_err("R4: string-match in original buffer must quit on pending C-g");
    assert!(
        matches!(err, neovm_value::error::EvalError::Signal { .. }),
        "R4: expected quit signal, got {err:?}"
    );
    ctx.overwrite_owned_quit_flag(Value::NIL);

    // 2. `kill-local-variable 'inhibit-quit` immediately stops inhibiting quit.
    ctx.eval_str(
        r#"(progn
             (make-local-variable 'inhibit-quit)
             (setq inhibit-quit t))"#,
    )
    .expect("make inhibit-quit local t");
    assert!(ctx.is_inhibit_quit_live());
    ctx.eval_str("(kill-local-variable 'inhibit-quit)")
        .expect("kill-local-variable inhibit-quit");
    assert!(
        !ctx.is_inhibit_quit_live(),
        "R4: kill-local-variable must immediately expose default nil"
    );
    ctx.quit_requested.request();
    assert!(ctx.quit_pending());
    assert!(
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .is_err()
    );
    ctx.overwrite_owned_quit_flag(Value::NIL);

    // 3. `(makunbound 'inhibit-quit)`: attested GNU 31.1 refuses to unbind the
    //    built-in DEFVAR_LISP variable with `(error "Built-in variable may not be unbound : inhibit-quit")`
    //    and leaves `inhibit-quit` intact (and `is_inhibit_quit_live` also treats
    //    `Lookup::Unbound` as non-nil matching GNU `NILP(Qunbound) == false`).
    let makunbound_err = ctx
        .eval_str("(makunbound 'inhibit-quit)")
        .expect_err("R4: makunbound on built-in inhibit-quit must signal error like GNU 31.1");
    assert!(
        matches!(makunbound_err, neovm_value::error::EvalError::Signal { .. }),
        "R4: expected signal from makunbound inhibit-quit, got {makunbound_err:?}"
    );
    assert!(
        !ctx.is_inhibit_quit_live(),
        "R4: failed makunbound must leave inhibit-quit nil"
    );
    ctx.overwrite_owned_quit_flag(Value::NIL);

    // 4. JIT inline `let`-binding of `inhibit-quit` (exercised under
    //    `NEOVM_JIT_INLINE_VARS=bind`): live `inhibit-quit` lookup observes
    //    both `nil -> t -> nil` and `t -> nil -> t` dynamic bindings!
    ctx.eval_str(
        r#"(progn
             (fset 'r7-r4-jit-bind-t
                   (lambda (pat str set-qf)
                     (let ((inhibit-quit t))
                       (if set-qf (setq quit-flag t))
                       (string-match pat str))))
             (fset 'r7-r4-jit-bind-nil
                   (lambda (pat str)
                     (let ((inhibit-quit nil))
                       (string-match pat str))))
             (let ((i 0))
               (while (< i 120)
                 (r7-r4-jit-bind-t "a" "a" nil)
                 (r7-r4-jit-bind-nil "a" "a")
                 (setq i (1+ i)))))"#,
    )
    .expect("warm up r7-r4-jit-bind-{t,nil}");
    // 4a. `nil -> (JIT let inhibit-quit=t) -> (setq quit-flag t) -> string-match returns 0 -> unbind restores nil -> maybe_quit quits`.
    let m = ctx
        .eval_str(r#"(r7-r4-jit-bind-t "\\(?:a\\|b\\)*c" "ababc" t)"#)
        .expect("R4: JIT-inlined (let ((inhibit-quit t)) ...) must not abort string-match");
    assert_eq!(m, Value::fixnum(0));
    assert!(
        !ctx.is_inhibit_quit_live(),
        "R4: after JIT-inlined let exits, live inhibit-quit must be nil again"
    );
    assert!(
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .is_err(),
        "R4: after JIT-inlined let exits, pending quit-flag must quit immediately"
    );
    ctx.overwrite_owned_quit_flag(Value::NIL);

    // 4b. `t -> pending C-g -> (JIT let inhibit-quit=nil) -> string-match MUST quit -> unbind restores t`.
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();
    let err = ctx
        .eval_str(r#"(r7-r4-jit-bind-nil "\\(?:a\\|b\\)*c" "ababc")"#)
        .expect_err(
            "R4: JIT-inlined (let ((inhibit-quit nil)) ...) must signal quit on pending C-g",
        );
    assert!(
        matches!(err, neovm_value::error::EvalError::Signal { .. }),
        "R4: expected quit signal inside JIT let inhibit-quit=nil, got {err:?}"
    );
    assert!(
        ctx.is_inhibit_quit_live(),
        "R4: after JIT-inlined let unwinds, live inhibit-quit must be restored to t"
    );
    ctx.set_inhibit_quit_value(Value::NIL);
    ctx.overwrite_owned_quit_flag(Value::NIL);
}

/// #18052 r6 Finding F2a/b/c: `claim_pending_quit_for_idle_reader`,
/// `has_pending_quit_char_for_read_char`, and `consume_one_owned` MUST honour
/// `UnwindQuitScope` suspension so a `read-event` / `read_char` inside an
/// `unwind-protect` cleanup does NOT steal or count the outer suspended press.
#[test]
fn r6_f2_unwind_cleanup_hides_suspended_press_from_read_char_and_claim() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();

    // Enter an UnwindQuitScope suspending the 1st C-g press.
    let (saw_pending_for_read_char, raw_after_claim, pending_after_consume_one) = {
        let mut scope = crate::emacs_core::eval::specpdl::UnwindQuitScope::enter(&mut ctx);
        let c = scope.context();
        let has_pending = c.has_pending_quit_char_for_read_char();
        c.claim_pending_quit_for_idle_reader()
            .expect("claim inside cleanup must not steal suspended press");
        let raw_after = c.raw_quit_flag_value();
        let consumed_one = c.quit_requested.consume_one_owned();
        assert!(
            !consumed_one,
            "F2c: consume_one_owned must not take a suspended press"
        );
        let still_pending = c.quit_requested.observe().pending;
        scope.restore();
        (has_pending, raw_after, still_pending)
    };

    assert!(
        !saw_pending_for_read_char,
        "F2b: has_pending_quit_char_for_read_char must be false while press is suspended"
    );
    assert!(
        raw_after_claim.is_nil(),
        "F2a: claim_pending_quit_for_idle_reader must not claim suspended press"
    );
    assert_eq!(
        pending_after_consume_one, 0,
        "F2/N2: suspended press lives in Context::quit_suspensions during cleanup (cell pending == 0)"
    );
    assert_eq!(
        ctx.quit_flag_value(),
        Value::T,
        "F2a: outer quit-flag must still read t after cleanup returns"
    );
    assert_eq!(ctx.quit_requested.owned_pending(), 1);
}

/// #18052 r6 Finding F4: GNU computes `force_quit_count` at press time
/// (`keyboard.c:12715-12719`), so presses consumed by `(setq quit-flag nil)`
/// or a nonlocal `unwind-protect` drop are STILL counted:
/// `C-g; (setq quit-flag nil); (setq quit-flag t); C-g; C-g` => count 1, 2, 3 -> quits!
#[test]
fn r6_f4_press_time_force_quit_count_survives_nil_and_nonlocal_drop() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.set_inhibit_quit_value(Value::T);

    // 1. C-g -> (setq quit-flag nil) -> (setq quit-flag t) -> C-g -> C-g => QUITS!
    ctx.quit_requested.request();
    ctx.eval_str("(setq quit-flag nil)").unwrap();
    assert_eq!(
        ctx.quit_requested.force_quit_count_for_test(),
        1,
        "F4: press 1 consumed by (setq quit-flag nil) must still advance force_quit_count to 1"
    );
    ctx.eval_str("(setq quit-flag t)").unwrap();
    assert_eq!(ctx.quit_requested.force_quit_count_for_test(), 1);

    ctx.quit_requested.request();
    ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        .expect("F4: press 2 (total 2) must not yet clear inhibit-quit");
    assert!(ctx.inhibit_quit.is_truthy());

    ctx.quit_requested.request();
    assert!(
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .is_err(),
        "F4: press 3 (1 + 2 = 3) must clear inhibit-quit and signal quit like GNU"
    );
    assert!(ctx.inhibit_quit.is_nil());

    // 2. Nonlocal unwind drop also counts the dropped press at press time.
    ctx.quit_requested.clear();
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();
    ctx.eval_str("(catch 'done (unwind-protect nil (throw 'done t)))")
        .expect("nonlocal throw out of cleanup");
    assert!(ctx.quit_flag_value().is_nil());
    assert_eq!(
        ctx.quit_requested.force_quit_count_for_test(),
        1,
        "F4: press dropped by nonlocal unwind cleanup must still advance force_quit_count to 1"
    );
    ctx.eval_str("(setq quit-flag t)").unwrap();
    ctx.quit_requested.request_n(2);
    assert!(
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .is_err(),
        "F4: 2 presses after nonlocal drop + (setq quit-flag t) must reach 3 and quit"
    );
    assert!(ctx.inhibit_quit.is_nil());
}

/// #18052 r6 Finding F6: an owner-slab outer `(let ((quit-flag nil)) ...)`
/// when a non-Main owner owns a pending `C-g` press MUST materialize the outer
/// `t` strictly onto THIS owner's binding record (`UndoTarget::Previous(t)`)
/// and NEVER write `t` into the shared canonical `LispObjFwd` (so Main never
/// sees a leaked `t` and Main's `(setq quit-flag nil)` cannot erase it).
#[test]
fn r6_f6_outer_let_on_non_main_owner_stays_owner_local() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    // Admit multi-owner thread projections (the real Green/parallel path that
    // wraps `quit-flag` in a `ThreadProjectionDescriptor` and installs the
    // owner slab), then configure this owner as a non-Main owner while Main
    // is idle (`main_owns_keyboard_quit == false`).
    ctx.admit_threads().expect("admit multi-owner projections");
    let qf_sym = neovm_value::intern::intern("quit-flag");
    assert!(
        ctx.obarray.thread_projection_of(qf_sym).is_some(),
        "quit-flag must be thread-projected after admit_threads"
    );
    ctx.quit_requested = ctx.quit_requested.with_non_main_owner(true);
    ctx.quit_requested.set_main_owns_keyboard_quit(false);
    neovm_value::quit::install_quit_requested_tls(ctx.quit_requested.clone());
    ctx.set_inhibit_quit_value(Value::T);

    // Non-Main owner owns 1 pending C-g; shared canonical LispObjFwd raw word is still nil.
    ctx.quit_requested.request();
    assert!(
        ctx.obarray
            .canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, qf_sym)
            .unwrap_or(Value::NIL)
            .is_nil(),
        "canonical raw quit-flag starts nil"
    );

    // Enter outer `(let ((quit-flag nil)) ...)`, verify canonical raw stays nil,
    // simulate Main's `(setq quit-flag nil)` while inside let (writing nil to
    // canonical raw with a Main baseline hiding the peer press), and verify
    // outer `t` is restored on exit without leaking to canonical or leaving a
    // zombie `Bound` slot in the owner slab.
    let inside = ctx
        .eval_str("(let ((quit-flag nil)) quit-flag)")
        .expect("outer let on non-Main owner");
    assert!(inside.is_nil(), "F6: inside let, quit-flag must be nil");
    assert!(
        ctx.obarray
            .canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, qf_sym)
            .unwrap_or(Value::NIL)
            .is_nil(),
        "F6: non-Main owner's outer let MUST NOT leak t into shared canonical LispObjFwd"
    );
    assert!(
        ctx.owner_default_binding(qf_sym).is_none(),
        "F6: exiting outer let must leave OwnerSlab unbound (no zombie Bound slot)"
    );
    assert_eq!(
        ctx.quit_flag_value(),
        Value::T,
        "F6: exiting outer let must restore t owner-locally on the non-Main owner"
    );

    // Also verify nested `(let ((quit-flag nil)) ...)` while a simulated Main
    // callback writes `(setq quit-flag nil)` cannot destroy the non-Main press.
    let obs = ctx.quit_requested.observe();
    let main_cb = ctx
        .quit_requested
        .with_non_main_owner(false)
        .with_idle_in_read_char(true);
    main_cb.set_main_owns_keyboard_quit(false);
    main_cb.set_main_callback_peer_quit_baseline(Some((obs.drain_epoch, obs.pending)));
    let inside_with_main_clear = ctx
        .eval_str("(let ((quit-flag nil)) (setq quit-flag nil) quit-flag)")
        .expect("outer let + inner setq nil");
    assert!(inside_with_main_clear.is_nil());
    // Main callback with peer baseline=1 calls overwrite_owned -> consumes 0.
    assert_eq!(
        main_cb.overwrite_owned(true),
        0,
        "F6: Main callback overwrite_owned must NOT consume non-Main owner's press"
    );
    main_cb.set_main_callback_peer_quit_baseline(None);
    assert_eq!(
        ctx.quit_flag_value(),
        Value::T,
        "F6: non-Main owner's outer press survives inner setq nil AND Main's overwrite_owned"
    );
}

/// #18052 r6 Finding F3: structural `syn` AST class-closing architecture guard.
///
/// Closes every fail-open hole from r5:
/// 1. Parses every production `.rs` file with `syn::parse_file` and skips ONLY
///    individual items annotated with `#[cfg(test)]` / `#[cfg(any(test, ...))]`
///    (never stopping at an early `#[cfg(test)]` block!).
/// 2. Matches full AST call/method/assign/macro nodes regardless of line count.
/// 3. Tracks function-local `let q = ...quit-flag...` aliases (`SymId` / str).
/// 4. Covers ALL variable-writer families (`assign*`, `set_variable*`,
///    `store_variable*`, `set_symbol_value*`, `set_canonical_value*`,
///    `set_internal*`, `set_default*`, `builtin_set`, `set_slot`), `set_raw`,
///    direct field writes `*.quit_flag =`, and macro token streams.
/// 5. Enforces an exact per-(file, function) allowlist (zero whole-file
///    allowlists) and fails CLOSED on unreadable dirs/files or parse errors.
#[test]
fn sf2_no_production_set_quit_flag_value_calls() {
    use std::collections::HashSet;
    use syn::visit::{self, Visit};

    const FORBIDDEN_VAR_WRITER_PREFIXES: &[&str] = &[
        "assign",
        "set_variable",
        "store_variable",
        "set_symbol_value",
        "set_canonical_value",
        "set_internal",
        "set_default",
        "specbind",
        "seed_value",
        "seed_symbol",
        "bind_symbol",
        "set_projected",
        "store_runtime_binding",
        "set_value_id",
    ];
    const FORBIDDEN_VAR_WRITER_EXACT: &[&str] = &["builtin_set", "set_slot"];

    /// Exact per-(file-suffix, qualified-item) allowlist for `set_quit_flag_raw_value`
    /// (#18052 r8 R3 NIT: keys on `TypeName::fn_name` for impl methods, never bare fn name).
    const RAW_WRITE_ALLOWLIST: &[(&str, &str)] = &[
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::overwrite_owned_quit_flag",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::promote_owned_pending_quit_flag",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::clear_claimed_quit_flag_for_unread_quit_char",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::apply_single_quit_press_effect",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::clear_quit_flag_after_read_char_under_inhibit_quit",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::clear_quit_flag_after_read_key_sequence_event",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::suspend_quit_state",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::restore_quit_suspension",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/keyboard.rs",
            "Context::try_synthesize_quit_char_for_read_char",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/green/switch.rs",
            "Context::green_host_typed",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/green/switch.rs",
            "Context::parallel_host_typed",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/green/switch.rs",
            "Context::green_main_job_with",
        ),
    ];

    /// Exact per-(file-suffix, qualified-item) allowlist for direct `*.quit_flag =` writes.
    const FIELD_WRITE_ALLOWLIST: &[(&str, &str)] = &[
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::set_quit_flag_raw_value",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/mod.rs",
            "Context::sync_cached_runtime_binding_by_id",
        ),
        // Separate `bool` field on `CommandLoop` (not `Context::quit_flag`).
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/data/command_loop.rs",
            "CommandLoop::signal_quit",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/data/command_loop.rs",
            "CommandLoop::check_quit",
        ),
    ];

    /// Exact per-(file-suffix, qualified-item) allowlist for internal `set_canonical_value_raw`
    /// / `set_slot` / bootstrap seed inside `set_quit_flag_raw_value` and runtime boot.
    const VAR_WRITER_ALLOWLIST: &[(&str, &str)] = &[
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/mod.rs",
            "install_core_eval_symbols",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "Context::set_quit_flag_raw_value",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/mod.rs",
            "seed_builtin_runtime_symbols",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/eval/mod.rs",
            "seed_runtime_bindings",
        ),
    ];

    fn is_forbidden_var_writer(name: &str) -> bool {
        FORBIDDEN_VAR_WRITER_EXACT.contains(&name)
            || FORBIDDEN_VAR_WRITER_PREFIXES
                .iter()
                .any(|p| name == *p || name.starts_with(&format!("{p}_")))
    }

    /// Structural `syn::Meta` parser for `#[cfg(...)]` (#18052 r7 R3):
    /// returns `true` ONLY when the cfg predicate is satisfiable EXCLUSIVELY
    /// under `test` or `feature = "test-support"`. NEVER matches `not(...)`
    /// (`#[cfg(not(test))]` and `#[cfg(not(feature = "test-support"))]` are
    /// production code and MUST be scanned!) and fails CLOSED on parse errors.
    fn cfg_meta_is_test_only(meta: &syn::Meta) -> bool {
        match meta {
            syn::Meta::Path(path) => path.is_ident("test"),
            syn::Meta::NameValue(nv) => {
                if !nv.path.is_ident("feature") {
                    return false;
                }
                matches!(
                    &nv.value,
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(s),
                        ..
                    }) if s.value() == "test-support"
                )
            }
            syn::Meta::List(list) => {
                if list.path.is_ident("not") {
                    // `not(...)` can NEVER prove an item is test-only.
                    return false;
                }
                let Ok(nested) = list.parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                ) else {
                    // Fail closed: scan unparseable cfg predicates as production.
                    return false;
                };
                if list.path.is_ident("all") {
                    nested.iter().any(cfg_meta_is_test_only)
                } else if list.path.is_ident("any") {
                    !nested.is_empty() && nested.iter().all(cfg_meta_is_test_only)
                } else {
                    false
                }
            }
        }
    }

    fn has_cfg_test_attr(attrs: &[syn::Attribute]) -> bool {
        attrs.iter().any(|attr| {
            if !attr.path().is_ident("cfg") {
                return false;
            }
            let Ok(inner) = attr.parse_args::<syn::Meta>() else {
                return false;
            };
            cfg_meta_is_test_only(&inner)
        })
    }

    fn tokens_mention_quit_flag(
        tokens: &str,
        locals: &HashSet<String>,
        helper_fns: &HashSet<String>,
    ) -> bool {
        if tokens.contains("\"quit-flag\"")
            || tokens.contains("quit_flag_symbol")
            || tokens.contains("QUIT_FLAG")
            || tokens.contains("QQUIT_FLAG")
        {
            return true;
        }
        if locals.is_empty() && helper_fns.is_empty() {
            return false;
        }
        tokens
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|tok| locals.contains(tok) || helper_fns.contains(tok))
    }

    fn expr_mentions_quit_flag(
        expr: &syn::Expr,
        locals: &HashSet<String>,
        helper_fns: &HashSet<String>,
    ) -> bool {
        struct MentionFinder<'a> {
            locals: &'a HashSet<String>,
            helper_fns: &'a HashSet<String>,
            found: bool,
        }
        impl<'ast> Visit<'ast> for MentionFinder<'_> {
            fn visit_lit_str(&mut self, node: &'ast syn::LitStr) {
                if node.value() == "quit-flag" {
                    self.found = true;
                }
            }
            fn visit_ident(&mut self, node: &'ast syn::Ident) {
                let s = node.to_string();
                if s == "quit_flag_symbol"
                    || s == "QUIT_FLAG"
                    || s == "QQUIT_FLAG"
                    || s.contains("QUIT_FLAG")
                    || self.locals.contains(&s)
                    || self.helper_fns.contains(&s)
                {
                    self.found = true;
                }
            }
            fn visit_macro(&mut self, node: &'ast syn::Macro) {
                if tokens_mention_quit_flag(&node.tokens.to_string(), self.locals, self.helper_fns)
                {
                    self.found = true;
                }
                visit::visit_macro(self, node);
            }
        }
        let mut finder = MentionFinder {
            locals,
            helper_fns,
            found: false,
        };
        finder.visit_expr(expr);
        finder.found
    }

    /// Recursively collect every bound identifier inside a `syn::Pat` (handles
    /// tuple patterns `let (q, _) = ...`, tuple structs, struct destructuring,
    /// references, and type ascriptions, #18052 r7 R3/R5).
    fn collect_pat_idents(pat: &syn::Pat, out: &mut Vec<String>) {
        match pat {
            syn::Pat::Ident(pi) => {
                out.push(pi.ident.to_string());
                if let Some((_, sub)) = &pi.subpat {
                    collect_pat_idents(sub, out);
                }
            }
            syn::Pat::Type(pt) => collect_pat_idents(&pt.pat, out),
            syn::Pat::Reference(pr) => collect_pat_idents(&pr.pat, out),
            syn::Pat::Tuple(pt) => {
                for elem in &pt.elems {
                    collect_pat_idents(elem, out);
                }
            }
            syn::Pat::TupleStruct(pts) => {
                for elem in &pts.elems {
                    collect_pat_idents(elem, out);
                }
            }
            syn::Pat::Struct(ps) => {
                for field in &ps.fields {
                    collect_pat_idents(&field.pat, out);
                }
            }
            syn::Pat::Slice(ps) => {
                for elem in &ps.elems {
                    collect_pat_idents(elem, out);
                }
            }
            syn::Pat::Paren(pp) => collect_pat_idents(&pp.pat, out),
            _ => {}
        }
    }

    /// Collect any file-local helper `fn` whose body returns a quit-flag symbol
    /// expression (e.g. `fn quit_sym() -> SymId { intern("quit-flag") }`,
    /// #18052 r7 R3/R5) so calls to that helper inside writers are flagged.
    fn collect_quit_sym_helper_fns(parsed: &syn::File) -> HashSet<String> {
        struct HelperFinder {
            helpers: HashSet<String>,
        }
        impl HelperFinder {
            fn block_returns_quit_sym(block: &syn::Block) -> bool {
                let empty = HashSet::new();
                for stmt in &block.stmts {
                    match stmt {
                        syn::Stmt::Expr(expr, None) => {
                            if expr_mentions_quit_flag(expr, &empty, &empty) {
                                return true;
                            }
                        }
                        syn::Stmt::Expr(syn::Expr::Return(ret), _) => {
                            if let Some(expr) = &ret.expr
                                && expr_mentions_quit_flag(expr, &empty, &empty)
                            {
                                return true;
                            }
                        }
                        _ => {}
                    }
                }
                false
            }
        }
        impl<'ast> Visit<'ast> for HelperFinder {
            fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
                if has_cfg_test_attr(&node.attrs) {
                    return;
                }
                visit::visit_item_mod(self, node);
            }
            fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
                if has_cfg_test_attr(&node.attrs) {
                    return;
                }
                if !matches!(node.sig.output, syn::ReturnType::Default)
                    && Self::block_returns_quit_sym(&node.block)
                {
                    self.helpers.insert(node.sig.ident.to_string());
                }
                visit::visit_item_fn(self, node);
            }
            fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
                if has_cfg_test_attr(&node.attrs) {
                    return;
                }
                if !matches!(node.sig.output, syn::ReturnType::Default)
                    && Self::block_returns_quit_sym(&node.block)
                {
                    self.helpers.insert(node.sig.ident.to_string());
                }
                visit::visit_impl_item_fn(self, node);
            }
        }
        let mut finder = HelperFinder {
            helpers: HashSet::new(),
        };
        finder.visit_file(parsed);
        finder.helpers
    }

    fn impl_type_name(ty: &syn::Type) -> String {
        match ty {
            syn::Type::Path(tp) => tp
                .path
                .segments
                .last()
                .map_or_else(|| "<impl>".to_string(), |seg| seg.ident.to_string()),
            syn::Type::Reference(tr) => impl_type_name(&tr.elem),
            _ => "<impl>".to_string(),
        }
    }

    struct QuitWriteVisitor<'a> {
        rel_path: &'a str,
        helper_fns: HashSet<String>,
        impl_stack: Vec<String>,
        fn_stack: Vec<String>,
        local_stack: Vec<HashSet<String>>,
        hits: Vec<String>,
    }

    impl<'a> QuitWriteVisitor<'a> {
        fn current_fn(&self) -> &str {
            self.fn_stack.last().map_or("<top>", String::as_str)
        }

        fn current_locals(&self) -> HashSet<String> {
            let mut merged = HashSet::new();
            for frame in &self.local_stack {
                merged.extend(frame.iter().cloned());
            }
            merged
        }

        fn is_allowlisted(&self, table: &[(&str, &str)]) -> bool {
            let fn_name = self.current_fn();
            table.iter().any(|(suffix, allowed_fn)| {
                self.rel_path.ends_with(suffix) && fn_name == *allowed_fn
            })
        }

        fn check_call_name_and_args(
            &mut self,
            name: &str,
            args: &syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>,
        ) {
            if name == "set_quit_flag_value" {
                self.hits.push(format!(
                    "{}::{} (forbidden set_quit_flag_value)",
                    self.rel_path,
                    self.current_fn()
                ));
                return;
            }
            if name == "set_quit_flag_raw_value" {
                if !self.is_allowlisted(RAW_WRITE_ALLOWLIST) {
                    self.hits.push(format!(
                        "{}::{} (unallowlisted set_quit_flag_raw_value)",
                        self.rel_path,
                        self.current_fn()
                    ));
                }
                return;
            }
            if name == "set_raw"
                && !self
                    .rel_path
                    .ends_with("crates/neovm-value/src/forward/mod.rs")
            {
                self.hits.push(format!(
                    "{}::{} (forbidden LispObjFwd::set_raw outside forward/mod.rs)",
                    self.rel_path,
                    self.current_fn()
                ));
                return;
            }
            if is_forbidden_var_writer(name) && !self.is_allowlisted(VAR_WRITER_ALLOWLIST) {
                let locals = self.current_locals();
                if args
                    .iter()
                    .any(|arg| expr_mentions_quit_flag(arg, &locals, &self.helper_fns))
                {
                    self.hits.push(format!(
                        "{}::{} (forbidden {name} targeting quit-flag)",
                        self.rel_path,
                        self.current_fn()
                    ));
                }
            }
        }
    }

    impl<'ast> Visit<'ast> for QuitWriteVisitor<'_> {
        fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
            if has_cfg_test_attr(&node.attrs) {
                return;
            }
            visit::visit_item_mod(self, node);
        }

        fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
            if has_cfg_test_attr(&node.attrs) {
                return;
            }
            self.impl_stack.push(impl_type_name(&node.self_ty));
            visit::visit_item_impl(self, node);
            self.impl_stack.pop();
        }

        fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
            if has_cfg_test_attr(&node.attrs) {
                return;
            }
            self.fn_stack.push(node.sig.ident.to_string());
            self.local_stack.push(HashSet::new());
            visit::visit_item_fn(self, node);
            self.local_stack.pop();
            self.fn_stack.pop();
        }

        fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
            if has_cfg_test_attr(&node.attrs) {
                return;
            }
            let qual = match self.impl_stack.last() {
                Some(ty) => format!("{ty}::{}", node.sig.ident),
                None => node.sig.ident.to_string(),
            };
            self.fn_stack.push(qual);
            self.local_stack.push(HashSet::new());
            visit::visit_impl_item_fn(self, node);
            self.local_stack.pop();
            self.fn_stack.pop();
        }

        fn visit_local(&mut self, node: &'ast syn::Local) {
            if has_cfg_test_attr(&node.attrs) {
                return;
            }
            if let Some(init) = &node.init {
                let locals = self.current_locals();
                if expr_mentions_quit_flag(&init.expr, &locals, &self.helper_fns)
                    && let Some(frame) = self.local_stack.last_mut()
                {
                    let mut idents = Vec::new();
                    collect_pat_idents(&node.pat, &mut idents);
                    for ident in idents {
                        frame.insert(ident);
                    }
                }
            }
            visit::visit_local(self, node);
        }

        fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
            let name = node.method.to_string();
            self.check_call_name_and_args(&name, &node.args);
            visit::visit_expr_method_call(self, node);
        }

        fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
            if let syn::Expr::Path(ep) = node.func.as_ref()
                && let Some(seg) = ep.path.segments.last()
            {
                let name = seg.ident.to_string();
                self.check_call_name_and_args(&name, &node.args);
            }
            visit::visit_expr_call(self, node);
        }

        fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
            if let syn::Expr::Field(field) = node.left.as_ref()
                && let syn::Member::Named(member) = &field.member
                && member == "quit_flag"
                && !self.is_allowlisted(FIELD_WRITE_ALLOWLIST)
            {
                self.hits.push(format!(
                    "{}::{} (unallowlisted direct .quit_flag = field write)",
                    self.rel_path,
                    self.current_fn()
                ));
            }
            visit::visit_expr_assign(self, node);
        }

        fn visit_macro(&mut self, node: &'ast syn::Macro) {
            let tokens = node.tokens.to_string();
            let locals = self.current_locals();
            if tokens_mention_quit_flag(&tokens, &locals, &self.helper_fns) {
                let mentions_writer = tokens.contains("set_quit_flag_value")
                    || tokens.contains("set_quit_flag_raw_value")
                    || tokens.contains("set_raw")
                    || tokens.contains("quit_flag =")
                    || tokens
                        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .any(is_forbidden_var_writer);
                if mentions_writer {
                    self.hits.push(format!(
                        "{}::{} (macro invocation writing quit-flag)",
                        self.rel_path,
                        self.current_fn()
                    ));
                }
            }
            visit::visit_macro(self, node);
        }
    }

    fn scan_source(rel_path: &str, src: &str) -> Result<Vec<String>, String> {
        let parsed = syn::parse_file(src)
            .map_err(|err| format!("F3 fail-closed: failed to parse {rel_path}: {err}"))?;
        let helper_fns = collect_quit_sym_helper_fns(&parsed);
        let mut visitor = QuitWriteVisitor {
            rel_path,
            helper_fns,
            impl_stack: Vec::new(),
            fn_stack: Vec::new(),
            local_stack: Vec::new(),
            hits: Vec::new(),
        };
        visitor.visit_file(&parsed);
        Ok(visitor.hits)
    }

    // Planted-bypass negative controls covering EVERY bypass listed in F3 + r5.
    let planted_cases: &[(&str, &str, &str)] = &[
        (
            "planted after early #[cfg(test)] mod (F3 hole 1)",
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "#[cfg(test)]\nmod early_tests { fn t() {} }\nfn prod(ctx: &mut Context) {\n    ctx.assign(\"quit-flag\", Value::NIL);\n}\n",
        ),
        (
            ">4-line argument chain (F3 hole 2)",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    ctx.store_variable(\n        // line 1\n        // line 2\n        // line 3\n        // line 4\n        // line 5\n        ctx.quit_flag_symbol,\n        Value::T,\n    );\n}\n",
        ),
        (
            "local SymId alias (F3 hole 3)",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    let q = ctx.quit_flag_symbol;\n    ctx.set_variable_by_id(q, Value::NIL);\n}\n",
        ),
        (
            "set_internal* (F3 hole 4)",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    ctx.set_internal(ctx.quit_flag_symbol, Value::NIL);\n}\n",
        ),
        (
            "set_default* (F3 hole 4)",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    ctx.set_default(\"quit-flag\", Value::NIL);\n}\n",
        ),
        (
            "builtin_set (F3 hole 4)",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    builtin_set(ctx, vec![Value::symbol(\"quit-flag\"), Value::NIL]);\n}\n",
        ),
        (
            "slab.set_slot (F3 hole 4)",
            "crates/neovm-core/src/planted.rs",
            "fn f(slab: &mut Slab, quit_flag_symbol: SymId) {\n    slab.set_slot(quit_flag_symbol, Value::NIL);\n}\n",
        ),
        (
            "LispObjFwd::set_raw outside forward/mod.rs (F3 hole 4)",
            "crates/neovm-value/src/forward/thread_projection.rs",
            "fn f(obj: &LispObjFwd) {\n    obj.set_raw(Value::T);\n}\n",
        ),
        (
            "direct field write self.quit_flag = (F3 hole 4)",
            "crates/neovm-eval/src/emacs_core/runtime/eval/mod.rs",
            "fn rogue(&mut self) {\n    self.quit_flag = Value::NIL;\n}\n",
        ),
        (
            "macro invocation writing quit-flag (F3 hole 5)",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    my_macro!(ctx.set_variable(\"quit-flag\", Value::NIL));\n}\n",
        ),
        (
            "unallowlisted set_quit_flag_raw_value in keyboard.rs (F3 hole 6)",
            "crates/neovm-eval/src/emacs_core/runtime/eval/keyboard.rs",
            "fn rogue_menu(&mut self) {\n    self.set_quit_flag_raw_value(Value::T);\n}\n",
        ),
        (
            "unallowlisted set_quit_flag_raw_value in command_loop.rs (F3 hole 6)",
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "fn rogue_fn(&mut self) {\n    self.set_quit_flag_raw_value(Value::NIL);\n}\n",
        ),
        (
            "method set_quit_flag_value",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    ctx.set_quit_flag_value(Value::NIL);\n}\n",
        ),
        (
            "UFCS Context::assign",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    Context::assign(ctx, \"quit-flag\", Value::NIL);\n}\n",
        ),
        (
            "planted under #[cfg(not(test))] (r7 R3)",
            "crates/neovm-core/src/planted.rs",
            "#[cfg(not(test))]\nfn prod_only(ctx: &mut Context) {\n    ctx.assign(\"quit-flag\", Value::NIL);\n}\n",
        ),
        (
            "planted under #[cfg(not(feature = \"test-support\"))] (r7 R3)",
            "crates/neovm-core/src/planted.rs",
            "#[cfg(not(feature = \"test-support\"))]\nfn prod_only(ctx: &mut Context) {\n    ctx.store_variable(ctx.quit_flag_symbol, Value::NIL);\n}\n",
        ),
        (
            "helper fn returning quit symbol (r7 R3/R5)",
            "crates/neovm-core/src/planted.rs",
            "fn qsym() -> SymId {\n    intern(\"quit-flag\")\n}\nfn f(ctx: &mut Context) {\n    ctx.assign_by_id(qsym(), Value::NIL);\n}\n",
        ),
        (
            "tuple-pattern alias (r7 R3/R5)",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    let (q, _) = (ctx.quit_flag_symbol, 0);\n    ctx.set_variable_by_id(q, Value::NIL);\n}\n",
        ),
        (
            "Rust-side specbind writer (r7 R3/R5)",
            "crates/neovm-core/src/planted.rs",
            "fn f(ctx: &mut Context) {\n    ctx.specbind_by_id(ctx.quit_flag_symbol, Value::NIL);\n}\n",
        ),
        (
            "same-fn-name on wrong impl type (r8 R3 NIT)",
            "crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs",
            "struct Rogue;\nimpl Rogue {\n    fn suspend_quit_state(&mut self, ctx: &mut Context) {\n        ctx.set_quit_flag_raw_value(Value::NIL);\n    }\n}\n",
        ),
    ];
    for (label, path, snippet) in planted_cases {
        let caught = scan_source(path, snippet)
            .unwrap_or_else(|e| panic!("negative control snippet `{label}` failed to parse: {e}"));
        assert!(
            !caught.is_empty(),
            "F3 structural class guard failed to catch planted bypass: {label}"
        );
    }

    // Fail-closed negative control (F3 hole 7): unparseable Rust must return Err, not Ok([]).
    assert!(
        scan_source("crates/neovm-core/src/broken.rs", "fn broken( {").is_err(),
        "F3 structural guard must fail closed on unparseable Rust source"
    );

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates_dir = manifest_dir
        .parent()
        .expect("crates/ directory above neovm-eval");
    let mut stack = vec![crates_dir.to_path_buf()];
    let mut violations = Vec::new();
    let mut scanned_files = 0usize;
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).unwrap_or_else(|err| {
            panic!("F3 fail-closed: cannot read dir {}: {err}", dir.display())
        });
        for entry in entries {
            let entry = entry.unwrap_or_else(|err| {
                panic!(
                    "F3 fail-closed: unreadable dir entry in {}: {err}",
                    dir.display()
                )
            });
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if path.is_dir() {
                if matches!(
                    name_str.as_ref(),
                    "tests"
                        | "target"
                        | "neovm-oracle-tests"
                        | "neomacs-tui-tests"
                        | "neomacs-gui-tests"
                ) {
                    continue;
                }
                stack.push(path);
            } else if name_str.ends_with(".rs")
                && !name_str.ends_with("_test.rs")
                && name_str != "test_utils.rs"
            {
                let rel = path.to_string_lossy().replace('\\', "/");
                let src = std::fs::read_to_string(&path).unwrap_or_else(|err| {
                    panic!("F3 fail-closed: cannot read {}: {err}", path.display())
                });
                let hits = scan_source(&rel, &src).unwrap_or_else(|err| panic!("{err}"));
                violations.extend(hits);
                scanned_files += 1;
            }
        }
    }
    assert!(
        scanned_files > 100,
        "F3 fail-closed sanity: expected >100 scanned production files, got {scanned_files}"
    );
    assert!(
        violations.is_empty(),
        "r6 F3 structural class guard: production Rust code must write quit-flag ONLY via overwrite_owned_quit_flag or per-function allowlisted quit internals; found:\n{}",
        violations.join("\n")
    );
}

/// #18052 r8 N1 (MAJOR): when raw `quit-flag` is non-nil AND an owned `C-g`
/// press is also pending, `UnwindQuitScope::enter` MUST save BOTH raw value and
/// pending presses together so cleanups observe `quit-flag == nil` and never
/// signal `quit` even when binding `(let ((inhibit-quit nil)) ...)`, and both
/// are restored on normal cleanup exit (matching GNU `unbind_to` `eval.c:3940-3962`).
#[test]
fn r8_n1_unwind_quit_scope_suspends_owned_press_even_when_raw_quit_flag_non_nil() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.set_inhibit_quit_value(Value::T);
    ctx.eval_str("(setq quit-flag t)").unwrap();
    // Real C-g arrives while raw quit-flag is already non-nil under inhibit-quit = t.
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 1);
    assert_eq!(ctx.raw_quit_flag_value(), Value::T);

    // Direct UnwindQuitScope check (exact N1 seam without outer Backtrace unbind):
    // inside the scope, quit-flag MUST read nil and `(let ((inhibit-quit nil))
    // (eval '(+ 1 1)))` MUST return 2 without signaling quit.
    {
        let mut scope = crate::emacs_core::eval::specpdl::UnwindQuitScope::enter(&mut ctx);
        assert_eq!(
            scope.context().quit_flag_value(),
            Value::NIL,
            "N1: UnwindQuitScope must clear BOTH raw quit-flag and pending C-g"
        );
        assert_eq!(scope.context().quit_requested.owned_pending(), 0);
        let inside = scope
            .context()
            .eval_str(r#"(list quit-flag (let ((inhibit-quit nil)) (eval '(+ 1 1))))"#)
            .expect("N1: direct UnwindQuitScope cleanup must NOT signal quit");
        assert_eq!(
            crate::emacs_core::print::print_value_with_eval(scope.context(), &inside),
            "(nil 2)"
        );
        scope.restore();
    }
    assert_eq!(ctx.raw_quit_flag_value(), Value::T);
    assert_eq!(ctx.quit_requested.owned_pending(), 1);

    // Exact N1 Lisp reproducer (both interpreted and byte-compiled):
    let res = ctx
        .eval_str(
            r#"(let ((seen :unset)
                     (sum :unset))
                 (unwind-protect
                     nil
                   (setq seen quit-flag)
                   (setq sum (let ((inhibit-quit nil)) (eval '(+ 1 1)))))
                 (list seen sum (and quit-flag t)))"#,
        )
        .expect("N1: unwind-protect cleanup must NOT signal quit when raw quit-flag + pending C-g were both set");
    assert_eq!(
        crate::emacs_core::print::print_value_with_eval(&ctx, &res),
        "(nil 2 t)",
        "N1: cleanup must see quit-flag=nil, evaluate (+ 1 1)=>2, and restore quit-flag=t afterward"
    );
    assert_eq!(
        ctx.raw_quit_flag_value(),
        Value::T,
        "N1: saved raw quit-flag must be restored after normal cleanup"
    );
    assert_eq!(
        ctx.quit_requested.owned_pending(),
        1,
        "N1: suspended owned C-g press must also be restored after normal cleanup"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();
}

/// #18052 r8 R4 gap: `quit::quit_pending()` MUST derive live `inhibit-quit`
/// and raw `quit-flag` from the installed `Context` automatically without any
/// per-call-site `QuitPollPolicyGuard` opt-in (closing `resolve_font_definition`
/// and the entire unguarded leaf class).
#[test]
fn r8_r4_quit_pending_derives_policy_from_active_context_without_guard() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();

    // Global `inhibit-quit = t` with NO QuitPollPolicyGuard installed.
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();
    assert!(
        !neovm_value::quit::quit_pending(),
        "R4: quit_pending() must honour live inhibit-quit=t from active Context with NO per-site guard"
    );

    // Clearing `inhibit-quit` to nil immediately flips `quit_pending()` to true.
    ctx.eval_str("(setq inhibit-quit nil)").unwrap();
    assert!(
        neovm_value::quit::quit_pending(),
        "R4: quit_pending() must become true once inhibit-quit is nil"
    );
    ctx.quit_requested.clear();

    // Buffer-local `inhibit-quit = t` in b1 -> false inside b1, true after switch/kill-local/kill-all-local.
    let res = ctx
        .eval_str(
            r#"(let ((b1 (get-buffer-create "*r8-r4-b1*"))
                     (b2 (get-buffer-create "*r8-r4-b2*")))
                 (set-buffer b1)
                 (make-local-variable 'inhibit-quit)
                 (setq inhibit-quit t)
                 t)"#,
        )
        .unwrap();
    assert_eq!(res, Value::T);
    ctx.quit_requested.request();
    assert!(
        !neovm_value::quit::quit_pending(),
        "R4: buffer-local inhibit-quit=t must keep unguarded quit_pending() false"
    );
    let b1 = ctx.edit.buffers.find_buffer_by_name("*r8-r4-b1*").unwrap();
    let b2 = ctx.edit.buffers.find_buffer_by_name("*r8-r4-b2*").unwrap();
    ctx.switch_current_buffer(b2).unwrap();
    assert!(
        neovm_value::quit::quit_pending(),
        "R4: switching to buffer without local inhibit-quit must flip unguarded quit_pending() to true"
    );
    ctx.switch_current_buffer(b1).unwrap();
    assert!(!neovm_value::quit::quit_pending());
    ctx.eval_str("(kill-local-variable 'inhibit-quit)").unwrap();
    assert!(
        neovm_value::quit::quit_pending(),
        "R4: kill-local-variable must flip unguarded quit_pending() to true"
    );
    ctx.quit_requested.clear();
    ctx.eval_str("(progn (make-local-variable 'inhibit-quit) (setq inhibit-quit t))")
        .unwrap();
    ctx.quit_requested.request();
    assert!(!neovm_value::quit::quit_pending());
    ctx.eval_str("(kill-all-local-variables)").unwrap();
    assert!(
        neovm_value::quit::quit_pending(),
        "R4: kill-all-local-variables must flip unguarded quit_pending() to true"
    );
    ctx.quit_requested.clear();
}

/// #18052 r8 N2: while an owned `C-g` press is suspended by `UnwindQuitScope`
/// or by `(let ((quit-flag nil)) ...)` on an admitted owner, the fast-path
/// attention word reflects unsuspended pending only (`maybe_quit_hot_ok() == true`
/// and `quit_pending() == false`), matching GNU inside `(let ((quit-flag nil)) ...)`.
#[test]
fn r8_n2_suspended_quit_keeps_maybe_quit_and_quit_pending_on_fast_path() {
    let mut ctx = crate::emacs_core::eval::Context::new_with_threading(
        crate::emacs_core::eval::ThreadingMode::Green,
        crate::test_utils::unit_runtime(),
    );
    ctx.admit_threads().expect("admit_threads");
    ctx.setup_thread_locals();
    ctx.set_inhibit_quit_value(Value::T);

    // 1. UnwindQuitScope suspension keeps maybe_quit_hot_ok() true.
    ctx.quit_requested.request();
    assert!(!ctx.maybe_quit_hot_ok());
    {
        let mut scope = crate::emacs_core::eval::specpdl::UnwindQuitScope::enter(&mut ctx);
        assert!(
            scope.context().maybe_quit_hot_ok(),
            "N2: maybe_quit_hot_ok() must stay true while C-g is suspended by UnwindQuitScope"
        );
        assert!(
            !neovm_value::quit::quit_pending(),
            "N2: quit_pending() must stay false on fast path while suspended"
        );
        scope.restore();
    }
    assert!(
        !ctx.maybe_quit_hot_ok(),
        "N2: restored press must re-arm attention word"
    );
    assert_eq!(ctx.quit_requested.owned_pending(), 1);

    // 2. `(let ((quit-flag nil)) ...)` via specbind_owner also keeps maybe_quit_hot_ok() true.
    let sym = neovm_value::intern::intern("quit-flag");
    let count = ctx.specpdl.len();
    ctx.specbind_resolved(sym, Value::NIL).unwrap();
    assert!(
        ctx.maybe_quit_hot_ok(),
        "N2: maybe_quit_hot_ok() must stay true inside (let ((quit-flag nil)) ...)"
    );
    assert_eq!(ctx.quit_requested.owned_pending(), 0);
    // Nested inner `let` with a second C-g also stays on fast path and restores cleanly.
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 1);
    let inner_count = ctx.specpdl.len();
    ctx.specbind_resolved(sym, Value::NIL).unwrap();
    assert!(
        ctx.maybe_quit_hot_ok(),
        "N2: nested inner (let ((quit-flag nil)) ...) must also keep maybe_quit_hot_ok() true"
    );
    ctx.unbind_to(inner_count);
    assert_eq!(
        ctx.quit_requested.owned_pending(),
        1,
        "R1: exiting inner let must restore inner press"
    );
    ctx.unbind_to(count);
    assert_eq!(
        ctx.quit_requested.owned_pending(),
        1,
        "R1: exiting outer let must restore outer press (not duplicate inner press)"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();
}

/// #18052 r9 Item 1 (RED on r8): `quit::quit_pending()` must compute live
/// `(inhibit-quit, quit-flag)` at decision time rather than reading a cached
/// `QUIT_POLL_STATE_TLS` mirror, so:
/// 1. Non-current-buffer `LetLocal` unbind (`finish_local_binding_restoration`)
///    in buffer A while buffer B is current never clobbers B's live
///    `inhibit-quit` (in both directions: B=t/A=nil and mirror B=nil/A=t).
/// 2. Raw buffer switches (`BufferManager::set_current` bypassing
///    `sync_current_buffer_runtime_state`) immediately reflect the new buffer's
///    live `inhibit-quit` in `quit::quit_pending()` and `re-search-forward`.
#[test]
fn r9_item1_non_current_buffer_letlocal_unbind_and_raw_switch_keep_quit_pending_live() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();

    // Case 1: B has buffer-local inhibit-quit = t, A has buffer-local inhibit-quit = nil.
    // Enter `(let ((inhibit-quit t)) (set-buffer b))` starting in A: exiting `let`
    // runs `finish_local_binding_restoration` for A (restoring A's nil) while B is current.
    ctx.eval_str(
        r#"(progn
             (setq r9-buf-a (get-buffer-create " *r9-a*"))
             (setq r9-buf-b (get-buffer-create " *r9-b*"))
             (set-buffer r9-buf-a)
             (make-local-variable 'inhibit-quit)
             (setq inhibit-quit nil)
             (erase-buffer)
             (insert "ababc")
             (set-buffer r9-buf-b)
             (make-local-variable 'inhibit-quit)
             (setq inhibit-quit t)
             (erase-buffer)
             (insert "ababc")
             (goto-char (point-min))
             (set-buffer r9-buf-a)
             (let ((inhibit-quit t))
               (set-buffer r9-buf-b)))"#,
    )
    .expect("setup non-current-buffer LetLocal unbind (B=t, A=nil)");
    assert!(
        ctx.is_inhibit_quit_live(),
        "r9 Item 1: buffer B is current so live inhibit-quit must be t"
    );
    ctx.quit_requested.request();
    assert!(
        !neovm_value::quit::quit_pending(),
        "r9 Item 1: quit_pending() must read live B inhibit-quit=t after A's LetLocal unbind (RED on r8)"
    );
    let m = ctx
        .eval_str(r#"(progn (goto-char (point-min)) (re-search-forward "\\(?:a\\|b\\)*c" nil t))"#)
        .expect("r9 Item 1: re-search-forward in B with inhibit-quit=t + 1 C-g must succeed");
    assert_eq!(
        m,
        Value::fixnum(6),
        "r9 Item 1: re-search-forward must NOT falsely abort to nil when B has inhibit-quit=t"
    );
    assert_eq!(
        ctx.eval_str("quit-flag").unwrap(),
        Value::T,
        "r9 Item 1: quit-flag must remain t under inhibit-quit=t"
    );
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // Case 2 (mirror image): B has buffer-local inhibit-quit = nil, A has buffer-local inhibit-quit = t.
    // `(let ((inhibit-quit nil)) (set-buffer b))` starting in A: exiting `let` restores A's t while B is current.
    ctx.eval_str(
        r#"(progn
             (set-buffer r9-buf-a)
             (setq inhibit-quit t)
             (set-buffer r9-buf-b)
             (setq inhibit-quit nil)
             (set-buffer r9-buf-a)
             (let ((inhibit-quit nil))
               (set-buffer r9-buf-b)))"#,
    )
    .expect("setup mirror non-current-buffer LetLocal unbind (B=nil, A=t)");
    assert!(
        !ctx.is_inhibit_quit_live(),
        "r9 Item 1 mirror: buffer B is current so live inhibit-quit must be nil"
    );
    ctx.quit_requested.request();
    assert!(
        neovm_value::quit::quit_pending(),
        "r9 Item 1 mirror: quit_pending() must read live B inhibit-quit=nil after A's LetLocal unbind (RED on r8)"
    );
    let err = ctx
        .eval_str(r#"(progn (goto-char (point-min)) (re-search-forward "\\(?:a\\|b\\)*c" nil t))"#)
        .expect_err(
            "r9 Item 1 mirror: re-search-forward in B with inhibit-quit=nil + 1 C-g must quit",
        );
    assert!(matches!(err, neovm_value::error::EvalError::Signal { .. }));
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // Case 3: raw buffer switch via `BufferManager::set_current` (bypassing
    // `sync_current_buffer_runtime_state`, matching kill_buffer/window_cmds/minibuffer).
    let buf_a_id = ctx
        .edit
        .buffers
        .find_buffer_by_name(" *r9-a*")
        .expect("buf A exists");
    let buf_b_id = ctx
        .edit
        .buffers
        .find_buffer_by_name(" *r9-b*")
        .expect("buf B exists");
    ctx.edit.buffers.set_current(buf_a_id);
    ctx.quit_requested.request();
    assert!(
        !neovm_value::quit::quit_pending(),
        "r9 Item 1 raw switch: switching raw to buf A (inhibit-quit=t) must make quit_pending() false (RED on r8)"
    );
    ctx.edit.buffers.set_current(buf_b_id);
    assert!(
        neovm_value::quit::quit_pending(),
        "r9 Item 1 raw switch: switching raw to buf B (inhibit-quit=nil) must make quit_pending() true (RED on r8)"
    );
    ctx.quit_requested.clear();
}

/// #18052 r9 Item 4 extra row: a `let`-held press AND a new press inside
/// `UnwindQuitScope` both compose cleanly without losing or double-counting
/// either press.
#[test]
fn r9_let_held_press_plus_new_press_inside_unwind_quit_scope() {
    let mut ctx = crate::emacs_core::eval::Context::new_with_threading(
        crate::emacs_core::eval::ThreadingMode::Green,
        crate::test_utils::unit_runtime(),
    );
    ctx.admit_threads().expect("admit_threads");
    ctx.setup_thread_locals();
    ctx.set_inhibit_quit_value(Value::T);

    // Case A: outer press #1 is held by `(let ((quit-flag nil)) ...)`, press #2
    // arrives inside the `let`, `UnwindQuitScope` suspends press #2, a NEW press #3
    // arrives during cleanup inside `UnwindQuitScope`, and then `UnwindQuitScope`
    // and the outer `let` unwind in order.
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 1);
    let sym = neovm_value::intern::intern("quit-flag");
    let let_count = ctx.specpdl.len();
    ctx.specbind_resolved(sym, Value::NIL).unwrap();
    assert_eq!(
        ctx.quit_requested.owned_pending(),
        0,
        "let binding suspends outer press #1"
    );

    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 1);
    {
        let mut scope = crate::emacs_core::eval::specpdl::UnwindQuitScope::enter(&mut ctx);
        assert_eq!(
            scope.context().quit_requested.owned_pending(),
            0,
            "UnwindQuitScope suspends press #2"
        );
        scope.context().quit_requested.request();
        assert_eq!(
            scope.context().quit_requested.owned_pending(),
            1,
            "new press #3 inside UnwindQuitScope is visible immediately"
        );
        scope.restore();
    }
    assert_eq!(
        ctx.quit_requested.owned_pending(),
        1,
        "after UnwindQuitScope normal exit with new press #3, press #3 remains active without double-restoring press #2"
    );
    ctx.unbind_to(let_count);
    assert!(
        ctx.quit_requested.owned_pending() >= 1,
        "unbinding outer let preserves pending quit after press #1 + press #3"
    );
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    ctx.eval_str("(setq quit-flag nil)").unwrap();

    // Case B: outer press #1 is held by `(let ((quit-flag nil)) ...)`, and
    // `unbind_to(let_count)` runs INSIDE `UnwindQuitScope` while a new press #2
    // also arrives inside `UnwindQuitScope` (matching `unwind_to` unwinding a
    // `let` of `quit-flag` while a fresh C-g arrives during cleanup).
    ctx.quit_requested.request();
    let let_count_b = ctx.specpdl.len();
    ctx.specbind_resolved(sym, Value::NIL).unwrap();
    assert_eq!(ctx.quit_requested.owned_pending(), 0);
    {
        let mut scope = crate::emacs_core::eval::specpdl::UnwindQuitScope::enter(&mut ctx);
        scope.context().quit_requested.request();
        assert_eq!(scope.context().quit_requested.owned_pending(), 1);
        scope.context().unbind_to(let_count_b);
        assert!(
            scope.context().quit_requested.owned_pending() >= 1,
            "unbinding let inside UnwindQuitScope with a new press keeps quit pending"
        );
        scope.restore();
    }
    assert!(
        ctx.quit_requested.owned_pending() >= 1,
        "both let-held press and new press inside UnwindQuitScope survive restore"
    );
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    ctx.eval_str("(setq quit-flag nil)").unwrap();
}

/// #18052 r9 Item 2: two `Context`s sharing the same `World` (and therefore the
/// same `QuitRequestCell`) are distinguished by true per-Context identity
/// (`Arc::ptr_eq` on `current_buffer_id`), NOT `same_cell` on `QuitRequestCell`:
/// mutating/switching buffers on an inactive `Context` never clobbers the active
/// carrier's live `quit_pending()`.
#[test]
fn r9_item2_inactive_context_same_world_never_clobbers_active_carrier_quit_poll() {
    // Construct both Contexts while respecting the one-installed-heap-per-thread
    // invariant: park `ctx_b` after construction, share `QuitRequestCell` (as
    // Green/parallel owners in one World do), and install `ctx_a` as active.
    let mut ctx_b = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    crate::emacs_core::eval::park_carrier_tls();
    unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&ctx_b.tagged_heap) };

    let mut ctx_a = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx_a.setup_thread_locals();
    ctx_b.quit_requested = ctx_a.quit_requested.clone();
    ctx_a
        .eval_str(
            r#"(progn
                 (setq r9-i2-buf-t (get-buffer-create " *r9-i2-t*"))
                 (setq r9-i2-buf-nil (get-buffer-create " *r9-i2-nil*"))
                 (set-buffer r9-i2-buf-t)
                 (make-local-variable 'inhibit-quit)
                 (setq inhibit-quit t)
                 (set-buffer r9-i2-buf-nil)
                 (make-local-variable 'inhibit-quit)
                 (setq inhibit-quit nil)
                 (set-buffer r9-i2-buf-t))"#,
        )
        .expect("setup two buffers with distinct buffer-local inhibit-quit");
    let buf_nil_id = ctx_a
        .edit
        .buffers
        .find_buffer_by_name(" *r9-i2-nil*")
        .expect("buf-nil exists");

    // Mutate and drop inactive `ctx_b` (sharing `ctx_a`'s `QuitRequestCell`) while
    // `ctx_a` remains installed on this thread.
    ctx_b.set_inhibit_quit_value(Value::NIL);
    drop(ctx_b);

    // Active carrier ctx_a is in `r9-i2-buf-t` (inhibit-quit = t): 1 C-g MUST
    // keep quit_pending() == false, proving ctx_b neither clobbered nor
    // retracted ctx_a's live quit-poll view!
    ctx_a.quit_requested.request();
    assert!(
        !neovm_value::quit::quit_pending(),
        "r9 Item 2: inactive Context sharing QuitRequestCell must not clobber or retract active carrier"
    );

    // Switching ctx_a raw to buf_nil flips quit_pending() live to true.
    ctx_a.edit.buffers.set_current(buf_nil_id);
    assert!(
        neovm_value::quit::quit_pending(),
        "r9 Item 2: active carrier still resolves its own live buffer"
    );
    ctx_a.quit_requested.clear();
}
/// #18052 r10 Item 3: when `neovm-eval` has registered the live quit-poll hook
/// and `QUIT_REQUESTED_TLS` has a pending `C-g`, but the live view on this
/// thread is absent (e.g. retracted or carrier parked), `poll_quit_for_leaf()`
/// MUST fail toward `Continue` instead of `AbortForQuit` so `inhibit-quit` is
/// never ignored; `maybe_quit()` decides once a carrier is active.
#[test]
fn r10_item3_missing_live_view_fails_toward_continue() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.set_inhibit_quit_value(Value::T);
    ctx.quit_requested.request();
    assert_eq!(
        neovm_value::quit::poll_quit_for_leaf(),
        neovm_value::quit::LeafQuitPoll::Continue
    );

    // Retract ONLY the live view while leaving QUIT_REQUESTED_TLS armed.
    ctx.retract_live_quit_poll_view_if_installed();
    assert_eq!(
        neovm_value::quit::poll_quit_for_leaf(),
        neovm_value::quit::LeafQuitPoll::Continue,
        "r10 Item 3: absent live view with armed QUIT_REQUESTED_TLS must return Continue, not AbortForQuit"
    );
    assert!(
        !neovm_value::quit::quit_pending(),
        "r10 Item 3: quit_pending() must return false when live view is absent"
    );
    ctx.quit_requested.clear();
}

/// #18052 r9 Item 3: retry eligibility for controlling-TTY 2nd-`C-g` emergency
/// escape is strictly leaf-scoped via `RegexQuitControl` (ZERO TLS):
/// 1. Non-retryable polling leaves (`quit_pending()`, `predicate_match`, CCL)
///    NEVER abort on `ControllingTtyEmergencyEscape` (return `false` / match).
/// 2. Lisp callbacks running inside `re-search-forward`'s
///    `prepare_buffer_regexp_search` (`syntax-propertize-function`) do NOT run
///    under any retry-escape latch, so non-retryable leaves called from
///    `syntax-propertize` do not falsely abort on 2nd `C-g`.
#[test]
fn r9_item3_non_retryable_leaf_and_syntax_propertize_do_not_abort_on_tty_escape() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ESCAPE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn count_escape(_ctx: &mut crate::emacs_core::eval::Context) -> bool {
        ESCAPE_CALLS.fetch_add(1, Ordering::SeqCst);
        true
    }
    crate::test_utils::with_unit_tty_emergency_escape_hook(count_escape, || {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        ctx.setup_thread_locals();
        ctx.set_inhibit_quit_value(Value::T);
        ESCAPE_CALLS.store(0, Ordering::SeqCst);

        // Arm 2 C-g presses under inhibit-quit = t -> ControllingTtyEmergencyEscape.
        ctx.quit_requested.request_n(2);
        assert_eq!(
            neovm_value::quit::poll_quit_for_leaf(),
            neovm_value::quit::LeafQuitPoll::AbortForTtyEmergencyEscape
        );
        // Non-retryable `quit_pending()` MUST return false!
        assert!(
            !neovm_value::quit::quit_pending(),
            "r9 Item 3: non-retryable quit_pending() must return false on ControllingTtyEmergencyEscape"
        );
        // Non-retryable `predicate_match` MUST complete the match cleanly!
        let pat = neovm_value::heap_types::LispString::from_utf8(r"\(?:a\|b\)*c");
        assert!(
            neovm_text::emacs_core::regex::predicate_match(&pat, "ababc")
                .expect("predicate_match succeeds"),
            "r9 Item 3: non-retryable predicate_match must not abort on ControllingTtyEmergencyEscape"
        );
        // Retryable `RegexQuitControl` explicitly passed to `re-search-forward`
        // DOES unwind, run `maybe_quit()` -> TTY escape hook, and retry to match!
        ctx.eval_str(
            r#"(progn
                     (erase-buffer)
                     (insert "ababc")
                     (goto-char (point-min)))"#,
        )
        .unwrap();
        let pos = ctx
            .eval_str(r#"(re-search-forward "\\(?:a\\|b\\)*c" nil t)"#)
            .expect("r9 Item 3: re-search-forward must escape, continue, and finish matching");
        assert_eq!(pos, Value::fixnum(6));
        assert!(
            ESCAPE_CALLS.load(Ordering::SeqCst) >= 1,
            "r9 Item 3: retryable re-search-forward must invoke controlling-TTY escape hook"
        );
        ctx.overwrite_owned_quit_flag(Value::NIL);
    });
}

/// #18052 r10 Item 2: when the controlling-TTY emergency-escape host returns
/// `false`, `maybe_quit_slow` falls back to GNU's `force_quit_count` path and
/// `run_with_tty_escape_retry` does NOT hot-spin on 2nd `C-g` (completing the
/// match cleanly), while 3rd `C-g` breaks out of `inhibit-quit` and signals
/// `quit`.
#[test]
fn r10_item2_declining_tty_escape_host_does_not_spin_and_falls_back_to_force_quit_count() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static DECLINE_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn decline_escape(_ctx: &mut crate::emacs_core::eval::Context) -> bool {
        DECLINE_CALLS.fetch_add(1, Ordering::SeqCst);
        false
    }

    DECLINE_CALLS.store(0, Ordering::SeqCst);
    crate::test_utils::with_unit_tty_emergency_escape_hook(decline_escape, || {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        ctx.setup_thread_locals();
        ctx.set_inhibit_quit_value(Value::T);
        ctx.eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "ababc")
                 (goto-char (point-min)))"#,
        )
        .unwrap();

        // 2 C-g presses under inhibit-quit = t: host returns false ->
        // retry loop MUST NOT hot-spin; search completes cleanly and
        // preserves the 2 unconsumed presses for the 3rd-C-g fallback.
        ctx.quit_requested.request_n(2);
        let pos = ctx
            .eval_str(r#"(re-search-forward "\\(?:a\\|b\\)*c" nil t)"#)
            .expect("r10 Item 2: declining host on 2 C-g must not spin or signal quit");
        assert_eq!(pos, Value::fixnum(6));
        assert!(
            DECLINE_CALLS.load(Ordering::SeqCst) >= 1,
            "r10 Item 2: emergency-escape hook must have been attempted"
        );
        assert!(ctx.is_inhibit_quit_live());
        assert_eq!(ctx.quit_requested.owned_pending(), 2);

        // 3rd C-g under inhibit-quit = t: host returns false -> falls back
        // to GNU force_quit_count == 3, clearing inhibit-quit and signaling quit!
        ctx.quit_requested.request();
        let res = ctx.eval_str(
            r#"(progn
                 (goto-char (point-min))
                 (re-search-forward "\\(?:a\\|b\\)*c" nil t))"#,
        );
        assert!(
            matches!(
                res,
                Err(neovm_value::error::EvalError::Signal { symbol, .. })
                    if neovm_value::intern::resolve_sym(symbol) == "quit"
            ),
            "r10 Item 2: 3rd C-g with declining host must fall back to force_quit_count and signal quit, got {res:?}"
        );
        assert!(!ctx.is_inhibit_quit_live());
    });
}

/// #20153: `RegexQuitControl::poll_abort` uses a single-load global fast path
/// (`any_quit_request_raised()` testing `ASYNC_ATTENTION` bits `8..32`) with
/// zero TLS/`RefCell` traffic when no `C-g` is pending. Prove that:
/// 1. Raising non-quit `ASYNC_ATTENTION` bits (`ProfilerTick`, `OsSignal`,
///    `RingWaiter`) does NOT trip `any_quit_request_raised()`.
/// 2. A `C-g` arriving from another thread while `re_match_loop` is actively
///    backtracking flips `any_quit_request_raised()` true and immediately
///    aborts the regex inner loop with `quit`.
/// 3. Non-Main owner deferral and `inhibit-quit = t` semantics are preserved
///    on the fast path.
#[test]
fn regex_inner_loop_sees_pending_cg_through_global_fast_path() {
    use neovm_value::quit::{ASYNC_ATTENTION, AsyncSource, any_quit_request_raised};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Non-quit ASYNC_ATTENTION sources must NOT trip the quit-only mask.
    ASYNC_ATTENTION.raise(AsyncSource::ProfilerTick);
    ASYNC_ATTENTION.raise(AsyncSource::OsSignal);
    ASYNC_ATTENTION.raise_ring_waiter();
    let raised_while_non_quit = any_quit_request_raised();
    let _ = ASYNC_ATTENTION.take(AsyncSource::ProfilerTick);
    let _ = ASYNC_ATTENTION.take(AsyncSource::OsSignal);
    ASYNC_ATTENTION.clear_ring_waiter();
    assert!(
        !raised_while_non_quit,
        "non-quit ASYNC_ATTENTION bits must not trip any_quit_request_raised()"
    );

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.eval_str(
        r#"(progn
             (erase-buffer)
             (insert (make-string 60 ?a))
             (goto-char (point-min)))"#,
    )
    .unwrap();

    // Raise C-g from a background thread AFTER entering the runaway regex
    // inner loop so the matcher starts on the `!any_quit_request_raised()`
    // fast path and must wake immediately when `request()` sets the global
    // quit unit.
    let quit_handle = ctx.quit_requested.clone();
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = Arc::clone(&done);
    let bg = std::thread::spawn(move || {
        // Yield a few times so Main enters `re_match_loop` on the fast path,
        // then raise C-g until Main exits the matcher.
        for _ in 0..4 {
            std::thread::yield_now();
        }
        if !done_bg.load(Ordering::Acquire) {
            quit_handle.request();
        }
    });

    let res = ctx.eval_str(r#"(re-search-forward "\\(\\(?:a\\|a\\)*\\)\\1x" nil t)"#);
    done.store(true, Ordering::Release);
    bg.join().expect("background C-g thread");

    assert!(
        matches!(
            res,
            Err(neovm_value::error::EvalError::Signal { symbol, .. })
                if neovm_value::intern::resolve_sym(symbol) == "quit"
        ),
        "#20153: regex inner loop must observe pending C-g through global fast path, got {res:?}"
    );
    assert_eq!(ctx.quit_requested.owned_pending(), 0);
}

/// Literal `search-forward` / `search-backward` (`count` loop) and
/// `mapconcat #'identity` (huge list) must honor pending quit/termination state
/// inside their native loops (tested by invoking the builtins directly so outer
/// `eval_str` quit checks cannot mask a missing loop poll).
#[test]
fn literal_search_and_mapconcat_identity_poll_quit() {
    use neovm_value::value::Value;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.eval_str(
        r#"(progn
             (erase-buffer)
             (insert (make-string 200 ?a))
             (goto-char (point-min)))"#,
    )
    .unwrap();

    // Direct builtin call proves the search-forward `count` loop polls quit.
    ctx.quit_requested.request();
    let err = crate::emacs_core::builtins::search::builtin_search_forward_4(
        &mut ctx,
        Value::string("a"),
        Value::NIL,
        Value::T,
        Value::fixnum(100),
    )
    .expect_err("search-forward native loop must honor pending C-g");
    assert!(
        format!("{err:?}").contains("quit"),
        "search-forward native loop must signal quit, got {err:?}"
    );
    assert_eq!(ctx.quit_requested.owned_pending(), 0);

    // Direct builtin call proves the search-backward `count` loop polls quit.
    ctx.eval_str("(goto-char (point-max))").unwrap();
    ctx.quit_requested.request();
    let err = crate::emacs_core::builtins::search::builtin_search_backward(
        &mut ctx,
        vec![Value::string("a"), Value::NIL, Value::T, Value::fixnum(100)],
    )
    .expect_err("search-backward native loop must honor pending C-g");
    assert!(
        format!("{err:?}").contains("quit"),
        "search-backward native loop must signal quit, got {err:?}"
    );
    assert_eq!(ctx.quit_requested.owned_pending(), 0);

    // Direct builtin call proves mapconcat #'identity polls quit on huge lists.
    let huge = ctx
        .eval_str(r#"(make-list 70000 "x")"#)
        .expect("build 70000-element list");
    ctx.quit_requested.request();
    let err = crate::emacs_core::builtins::higher_order::builtin_mapconcat(
        &mut ctx,
        vec![Value::symbol("identity"), huge, Value::string("")],
    )
    .expect_err("mapconcat #'identity native loop must honor pending C-g");
    assert!(
        format!("{err:?}").contains("quit"),
        "mapconcat #'identity native loop must signal quit, got {err:?}"
    );
    assert_eq!(ctx.quit_requested.owned_pending(), 0);
}

/// N1 + #20882 Item 1: `search-forward` / `search-backward` with `count > 1`
/// must NOT leave buffer point moved to an intermediate match `k-1` when `C-g`
/// quits at step `k` (GNU `src/search.c:1101` sets point only after all steps
/// succeed), while matching GNU `match-data` semantics:
/// - `boyer_moore`-eligible patterns (`src/search.c:1488-1494, 2046`) update
///   `match-data` on every matched step (leaving `match-data` at match `k-1`);
/// - `simple_search` patterns (`src/search.c:1730-1737`, e.g. `ÿ`/`Ÿ` crossing
///   a 64-codepoint group under `case-fold-search = t`) only set `match-data`
///   when `n == 0`, preserving prior `match-data` on mid-count quit or failure.
#[test]
fn literal_search_mid_count_quit_preserves_original_point() {
    use crate::emacs_core::builtins::search::{
        LiteralSearchKind, builtin_search_literal_in_context_with_step_hook,
    };
    use neovm_value::value::Value;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    // Install a case table with the Unicode `Ÿ` (U+0178) <-> `ÿ` (U+00FF)
    // cross-64-group pair so `simple_search` eligibility is exercised in bare
    // `unit_runtime()` (matching GNU's `characters.el` standard case table).
    ctx.eval_str(
        r#"(let ((ct (copy-sequence (standard-case-table))))
             (aset ct #x0178 #x00ff)
             (aset ct #x00ff #x00ff)
             (set-char-table-extra-slot ct 0 nil)
             (set-char-table-extra-slot ct 1 nil)
             (set-char-table-extra-slot ct 2 nil)
             (set-case-table ct))"#,
    )
    .expect("install cross-group case table");

    // 1. Boyer-Moore eligible ASCII pattern: point preserved, match-data updated
    //    to match #24 (bytes/chars 24..25 forward, 177..178 backward).
    ctx.eval_str(
        r#"(progn
             (erase-buffer)
             (insert (make-string 200 ?a))
             (goto-char (point-min))
             (string-match "keep" "xxkeepyy"))"#,
    )
    .unwrap();
    let mode = ctx.symbol_mode();
    let bm_needle = Value::string("a");
    let bm_roots = ctx.save_eval_temp_roots();
    ctx.push_eval_temp_root(bm_needle);
    let args = [bm_needle, Value::NIL, Value::T, Value::fixnum(100)];
    let mut steps = 0usize;
    let err = builtin_search_literal_in_context_with_step_hook(
        &mut ctx,
        LiteralSearchKind::Forward,
        true,
        true,
        &args,
        mode,
        |eval| {
            steps += 1;
            if steps == 25 {
                eval.quit_requested.request();
            }
            eval.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
                .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        },
    )
    .expect_err("search-forward mid-count must quit on C-g");
    assert!(format!("{err:?}").contains("quit"), "{err:?}");
    assert_eq!(steps, 25);
    assert_eq!(
        ctx.eval_str("(point)").unwrap(),
        Value::fixnum(1),
        "N1: quit mid-count in search-forward must preserve original point 1"
    );
    assert_eq!(
        ctx.eval_str("(equal (list (match-beginning 0) (match-end 0)) '(24 25))")
            .unwrap(),
        Value::T,
        "N1/BM: boyer_moore mid-count quit must leave match-data on match 24 like GNU"
    );

    ctx.eval_str("(goto-char (point-max))").unwrap();
    let start_max = ctx.eval_str("(point)").unwrap();
    let mut bsteps = 0usize;
    let berr = builtin_search_literal_in_context_with_step_hook(
        &mut ctx,
        LiteralSearchKind::Backward,
        true,
        true,
        &args,
        mode,
        |eval| {
            bsteps += 1;
            if bsteps == 25 {
                eval.quit_requested.request();
            }
            eval.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
                .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        },
    )
    .expect_err("search-backward mid-count must quit on C-g");
    assert!(format!("{berr:?}").contains("quit"), "{berr:?}");
    assert_eq!(bsteps, 25);
    assert_eq!(
        ctx.eval_str("(point)").unwrap(),
        start_max,
        "N1: quit mid-count in search-backward must preserve original point-max"
    );
    assert_eq!(
        ctx.eval_str("(equal (list (match-beginning 0) (match-end 0)) '(177 178))")
            .unwrap(),
        Value::T,
        "N1/BM: boyer_moore backward mid-count quit must leave match-data on match 24 like GNU"
    );
    ctx.restore_eval_temp_roots(bm_roots);

    // 2. simple_search pattern (`ÿ` with `case-fold-search = t`, crossing 64-char
    //    group with `Ÿ`): BOTH point AND prior match-data are preserved on
    //    mid-count quit (forward & backward).
    ctx.eval_str(
        r#"(progn
             (erase-buffer)
             (insert (make-string 200 ?ÿ))
             (goto-char (point-min))
             (string-match "keep" "xxkeepyy"))"#,
    )
    .unwrap();
    assert_eq!(
        ctx.eval_str("(equal (match-data t) '(2 6))").unwrap(),
        Value::T,
        "prior match-data must be (2 6)"
    );
    let simple_needle = Value::string("ÿ");
    let simple_roots = ctx.save_eval_temp_roots();
    ctx.push_eval_temp_root(simple_needle);
    let simple_args = [simple_needle, Value::NIL, Value::T, Value::fixnum(100)];
    let mut ssteps = 0usize;
    let serr = builtin_search_literal_in_context_with_step_hook(
        &mut ctx,
        LiteralSearchKind::Forward,
        true,
        true,
        &simple_args,
        mode,
        |eval| {
            ssteps += 1;
            if ssteps == 25 {
                eval.quit_requested.request();
            }
            eval.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
                .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        },
    )
    .expect_err("simple_search forward mid-count must quit on C-g");
    assert!(format!("{serr:?}").contains("quit"), "{serr:?}");
    assert_eq!(ctx.eval_str("(point)").unwrap(), Value::fixnum(1));
    assert_eq!(
        ctx.eval_str("(equal (match-data t) '(2 6))").unwrap(),
        Value::T,
        "N1/simple_search: forward mid-count quit must preserve prior match-data like GNU"
    );

    ctx.eval_str("(goto-char (point-max))").unwrap();
    let simple_max = ctx.eval_str("(point)").unwrap();
    let mut sbsteps = 0usize;
    let sberr = builtin_search_literal_in_context_with_step_hook(
        &mut ctx,
        LiteralSearchKind::Backward,
        true,
        true,
        &simple_args,
        mode,
        |eval| {
            sbsteps += 1;
            if sbsteps == 25 {
                eval.quit_requested.request();
            }
            eval.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
                .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        },
    )
    .expect_err("simple_search backward mid-count must quit on C-g");
    assert!(format!("{sberr:?}").contains("quit"), "{sberr:?}");
    assert_eq!(ctx.eval_str("(point)").unwrap(), simple_max);
    assert_eq!(
        ctx.eval_str("(equal (match-data t) '(2 6))").unwrap(),
        Value::T,
        "N1/simple_search: backward mid-count quit must preserve prior match-data like GNU"
    );
    ctx.restore_eval_temp_roots(simple_roots);
}

#[test]
fn literal_search_roots_pattern_across_mid_search_gc() {
    use crate::emacs_core::builtins::search::{
        LiteralSearchKind, builtin_search_literal_in_context_with_step_hook,
    };
    use neovm_value::value::Value;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.eval_str(
        r#"(progn
             (erase-buffer)
             (insert "xx needle yy needle zz needle")
             (goto-char (point-min)))"#,
    )
    .unwrap();
    let mode = ctx.symbol_mode();

    // Single-step path (`steps == 1`): `on_step` forces an exact GC + string
    // allocation churn before the needle is matched.
    let single_args = [
        Value::string("needle"),
        Value::NIL,
        Value::T,
        Value::fixnum(1),
    ];
    let pos1 = builtin_search_literal_in_context_with_step_hook(
        &mut ctx,
        LiteralSearchKind::Forward,
        false,
        true,
        &single_args,
        mode,
        |eval| {
            eval.gc_collect_exact();
            for i in 0..128 {
                let _ = Value::string(format!("churn-{i:04}"));
            }
            eval.gc_collect_exact();
            Ok(())
        },
    )
    .expect("single-step literal search must root pattern across on_step GC");
    assert_eq!(pos1, Value::fixnum(10));

    // Multi-step path (`steps == 3`): `on_step` forces exact GC + string churn
    // on every iteration.
    ctx.eval_str("(goto-char (point-min))").unwrap();
    let multi_args = [
        Value::string("needle"),
        Value::NIL,
        Value::T,
        Value::fixnum(3),
    ];
    let pos3 = builtin_search_literal_in_context_with_step_hook(
        &mut ctx,
        LiteralSearchKind::Forward,
        false,
        true,
        &multi_args,
        mode,
        |eval| {
            eval.gc_collect_exact();
            for i in 0..128 {
                let _ = Value::string(format!("multi-churn-{i:04}"));
            }
            eval.gc_collect_exact();
            Ok(())
        },
    )
    .expect("multi-step literal search must root pattern across on_step GC");
    assert_eq!(pos3, Value::fixnum(30));
}

/// #20882 Item 6: eval-level unit row exercising the `AbortForPendingSignal`
/// -> `run_with_tty_escape_retry` -> double `maybe_quit()` -> `quit` path
/// directly under `unit_runtime()` (where the default double returns Continue).
#[test]
fn eval_level_abort_for_pending_os_signal_signals_quit_via_double_maybe_quit() {
    use neovm_value::quit::{ASYNC_ATTENTION, AsyncSource, LeafOsSignalContext, LeafOsSignalPoll};
    use neovm_value::value::Value;

    fn poll_abort_on_sigusr1(_ctx: LeafOsSignalContext<'_>) -> LeafOsSignalPoll {
        LeafOsSignalPoll::AbortForPendingSignal
    }
    fn drain_arms_quit_flag(
        ctx: &mut crate::emacs_core::eval::Context,
    ) -> Result<(), neovm_value::error::Flow> {
        ASYNC_ATTENTION.take(AsyncSource::OsSignal);
        ctx.arm_debugger_for_debug_on_event();
        Ok(())
    }

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.eval_str("(setq debug-on-event 'sigusr1)").unwrap();
    // The drain hook arms `debug-on-quit`, so GNU enters the debugger
    // (`src/eval.c:2225-2234`) before `quit()` can unwind. The unit runtime's
    // default `debug-early` is not fbound. This debugger signals a
    // non-continuable quit, which is the error the row asserts; a debugger
    // that returns would continue the caller instead.
    ctx.eval_str("(setq debugger (lambda (&rest _) (signal 'quit nil)))")
        .unwrap();

    crate::test_utils::with_unit_os_signal_hooks(
        poll_abort_on_sigusr1,
        drain_arms_quit_flag,
        || {
            ASYNC_ATTENTION.raise(AsyncSource::OsSignal);
            let err = crate::emacs_core::builtins::search::builtin_string_match_slice(
                &mut ctx,
                &[
                    Value::string(r"\(\(?:a\|a\)*\)\1x"),
                    Value::string(&"a".repeat(30)),
                ],
            )
            .expect_err(
                "AbortForPendingSignal must unwind and signal quit via double maybe_quit()",
            );
            let _ = ASYNC_ATTENTION.take(AsyncSource::OsSignal);
            assert!(
                format!("{err:?}").contains("quit"),
                "expected quit, got {err:?}"
            );
            assert_eq!(ctx.eval_str("debug-on-quit").unwrap(), Value::T);
        },
    );
}

// ---------------------------------------------------------------------------
// Step 11 P2a: Unified single-claimant `QuitRequest::try_claim_quit` rows
// (Lead #21549 Conditions 1 & 2, Peer #21554 Requirements 1-4)
// ---------------------------------------------------------------------------

/// Step 11 P2a / Peer Req 4a: N OS threads racing `try_claim_quit(false, ...)`
/// on 1 press across repeated rounds must yield strictly ONE `Normal { presses: 1 }`
/// and N-1 `QuitClaim::None` on every round (Linux x86_64 & macOS arm64).
#[test]
fn p2a_single_claimant_n_threads_racing_one_press_yields_one_normal_claim() {
    use neovm_value::quit::{QuitClaim, QuitPollState, QuitRequest, TtyEscapePolicy};
    use std::sync::{Arc, Barrier};

    const THREADS: usize = 4;
    const ROUNDS: usize = 200;
    const POLL_NORMAL: QuitPollState = QuitPollState {
        inhibit_quit: false,
        raw_quit_flag_non_nil: false,
    };

    let req = QuitRequest::new();
    let start_barrier = Arc::new(Barrier::new(THREADS + 1));
    let end_barrier = Arc::new(Barrier::new(THREADS + 1));
    let claims = Arc::new(std::sync::Mutex::new(Vec::<QuitClaim>::new()));

    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let r = req.with_non_main_owner(true);
        let sb = Arc::clone(&start_barrier);
        let eb = Arc::clone(&end_barrier);
        let claims = Arc::clone(&claims);
        handles.push(std::thread::spawn(move || {
            for _ in 0..ROUNDS {
                sb.wait();
                let c = r.try_claim_quit(POLL_NORMAL, TtyEscapePolicy::Suppress);
                claims.lock().unwrap().push(c);
                eb.wait();
            }
        }));
    }

    for round in 0..ROUNDS {
        req.clear();
        req.set_main_owns_keyboard_quit(false);
        claims.lock().unwrap().clear();
        req.request();
        start_barrier.wait();
        end_barrier.wait();
        let results = claims.lock().unwrap();
        let normal_winners = results
            .iter()
            .filter(|c| matches!(c, QuitClaim::Normal { presses: 1 }))
            .count();
        let none_losers = results
            .iter()
            .filter(|c| matches!(c, QuitClaim::None))
            .count();
        assert_eq!(
            normal_winners, 1,
            "round {round}: strictly 1 Normal winner expected, got {:?}",
            *results
        );
        assert_eq!(
            none_losers,
            THREADS - 1,
            "round {round}: all other claimants must observe None, got {:?}",
            *results
        );
        assert_eq!(req.owned_pending(), 0);
    }

    for h in handles {
        h.join().unwrap();
    }
}

/// Step 11 P2a / Peer Req 4b + B2 + r6.1 A5:
/// - N OS threads racing `try_claim_quit` under `inhibit-quit` on 3 presses
///   yield strictly ONE `ForceQuit { presses: 3 }` and N-1 `None`, with
///   `force_quit_count == 3`.
/// - 1 or 2 presses under `inhibit-quit` yield 0 claims and preserve pending.
/// - A 4th press when `raw_quit_flag_non_nil == true` and `force_quit_count == 3`
///   yields `QuitClaim::None` (exact `count == 3` crossing, GNU `keyboard.c:12714-12718`).
/// - When `main_owns_keyboard_quit == true`, non-Main owners observe `QuitClaim::None` (B2).
#[test]
fn p2a_single_claimant_n_threads_racing_three_presses_under_inhibit_yields_one_force_quit() {
    use neovm_value::quit::{QuitClaim, QuitPollState, QuitRequest, TtyEscapePolicy};
    use std::sync::{Arc, Barrier};

    const THREADS: usize = 4;
    const ROUNDS: usize = 200;
    const POLL_NORMAL: QuitPollState = QuitPollState {
        inhibit_quit: false,
        raw_quit_flag_non_nil: false,
    };
    const POLL_INHIBIT: QuitPollState = QuitPollState {
        inhibit_quit: true,
        raw_quit_flag_non_nil: false,
    };
    const POLL_INHIBIT_RAW: QuitPollState = QuitPollState {
        inhibit_quit: true,
        raw_quit_flag_non_nil: true,
    };

    let req = QuitRequest::new();
    let owner = req.with_non_main_owner(true);

    // B2: deferral to Main blocks non-Main claims even for 3 presses.
    req.set_main_owns_keyboard_quit(true);
    req.request_n(3);
    assert_eq!(
        owner.try_claim_quit(POLL_NORMAL, TtyEscapePolicy::Suppress),
        QuitClaim::None
    );
    assert_eq!(
        owner.try_claim_quit(POLL_INHIBIT, TtyEscapePolicy::Suppress),
        QuitClaim::None
    );
    assert_eq!(req.owned_pending(), 3);
    req.clear();
    req.set_main_owns_keyboard_quit(false);

    // Below 3 presses under inhibit-quit: no claim, presses preserved.
    req.request_n(2);
    assert_eq!(
        owner.try_claim_quit(POLL_INHIBIT, TtyEscapePolicy::Suppress),
        QuitClaim::None
    );
    assert_eq!(req.owned_pending(), 2);
    req.clear();

    let start_barrier = Arc::new(Barrier::new(THREADS + 1));
    let end_barrier = Arc::new(Barrier::new(THREADS + 1));
    let claims = Arc::new(std::sync::Mutex::new(Vec::<QuitClaim>::new()));

    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let r = req.with_non_main_owner(true);
        let sb = Arc::clone(&start_barrier);
        let eb = Arc::clone(&end_barrier);
        let claims = Arc::clone(&claims);
        handles.push(std::thread::spawn(move || {
            for _ in 0..ROUNDS {
                sb.wait();
                let c = r.try_claim_quit(POLL_INHIBIT, TtyEscapePolicy::Suppress);
                claims.lock().unwrap().push(c);
                eb.wait();
            }
        }));
    }

    for round in 0..ROUNDS {
        req.clear();
        claims.lock().unwrap().clear();
        req.request_n(3);
        start_barrier.wait();
        end_barrier.wait();
        let results = claims.lock().unwrap();
        let force_winners = results
            .iter()
            .filter(|c| matches!(c, QuitClaim::ForceQuit { presses: 3 }))
            .count();
        let none_losers = results
            .iter()
            .filter(|c| matches!(c, QuitClaim::None))
            .count();
        assert_eq!(
            force_winners, 1,
            "round {round}: strictly 1 ForceQuit winner expected, got {:?}",
            *results
        );
        assert_eq!(
            none_losers,
            THREADS - 1,
            "round {round}: all other claimants must observe None, got {:?}",
            *results
        );
        assert_eq!(req.force_quit_count_for_test(), 3);
        assert_eq!(req.owned_pending(), 0);
    }

    for h in handles {
        h.join().unwrap();
    }

    // Exact count == 3 rule (r6.1 A5): a 4th press while raw quit-flag stayed
    // non-nil and force_quit_count == 3 does NOT trigger a second ForceQuit.
    assert_eq!(req.force_quit_count_for_test(), 3);
    req.request();
    assert_eq!(
        owner.try_claim_quit(POLL_INHIBIT_RAW, TtyEscapePolicy::Suppress),
        QuitClaim::None
    );
    assert_eq!(req.owned_pending(), 1);
    req.clear();
}

/// `#21794` F1 (HIGH): `set_inhibit_quit_value` on ForceQuit MUST write the
/// owner slab's `Channel::BufferLocal(buf)` `let` binding when a thread runs
/// `(with-current-buffer b (setq-local inhibit-quit 'orig) (let ((inhibit-quit t)) ...))`
/// so (1) the thread actually quits on the 3rd `C-g`, and (2) after the `let`
/// unwinds, `(buffer-local-value 'inhibit-quit b)` is still `'orig` (not `nil`).
#[test]
fn p2a_f1_force_quit_let_over_buffer_local_inhibit_quit_quits_and_restores_local() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_green_threading_mode_at_construction_for_test();
    ctx.start_green_threads()
        .expect("start Green threads to project inhibit-quit into owner slabs");

    // Drive real 3x C-g inside `(save-current-buffer (set-buffer b) (set (make-local-variable 'inhibit-quit) 'orig) (let ((inhibit-quit t)) ...))`
    // using a live Green worker (owner slab active!) so `Channel::BufferLocal(buf)` is exercised directly.
    ctx.eval_str(
        r#"(progn
             (setq p2a-f1-buf (get-buffer-create " *p2a-f1-worker*"))
             (save-current-buffer
               (set-buffer p2a-f1-buf)
               (set (make-local-variable 'inhibit-quit) 'orig))
             (setq p2a-f1-ready nil
                   p2a-f1-outcome nil)
             (setq p2a-f1-th
                   (make-thread
                    (lambda ()
                      (save-current-buffer
                        (set-buffer p2a-f1-buf)
                        (setq p2a-f1-outcome
                              (condition-case nil
                                  (let ((inhibit-quit t))
                                    (setq p2a-f1-ready t)
                                    (while t (thread-yield)))
                                (quit 'quitted)))))
                    "p2a-f1-worker"))
             (while (null p2a-f1-ready) (thread-yield)))"#,
    )
    .expect("spawn p2a-f1-worker");

    let control = ctx.green_control();
    let quit_bg = ctx.quit_requested.clone();
    let sender = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while control.main_owns_keyboard_quit() {
            assert!(
                std::time::Instant::now() < deadline,
                "Main never entered thread-join"
            );
            std::thread::yield_now();
        }
        quit_bg.request_n(3);
    });
    let out = ctx
        .eval_str(
            r#"(progn
                 (thread-join p2a-f1-th)
                 (list p2a-f1-outcome
                       (local-variable-p 'inhibit-quit p2a-f1-buf)
                       (buffer-local-value 'inhibit-quit p2a-f1-buf)))"#,
        )
        .expect("join p2a-f1-worker");
    sender.join().unwrap();
    assert_eq!(
        crate::emacs_core::print::print_value(&out),
        "(quitted t orig)",
        "F1: 3x C-g inside (let ((inhibit-quit t))) over buffer-local 'orig must quit and restore 'orig"
    );
    ctx.quit_requested.clear();
    ctx.set_quit_flag_value(Value::NIL);
    ctx.set_inhibit_quit_value(Value::NIL);
    ctx.green_teardown();
}

/// `#21794` F2 (MEDIUM): ForceQuit clearing a `let`-bound `inhibit-quit` MUST
/// NOT overwrite `global_quit_flags.inhibit_quit` when the canonical global
/// `inhibit-quit` is still `t`.
#[test]
fn p2a_f2_force_quit_in_let_preserves_global_inhibit_quit_mirror() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_green_threading_mode_at_construction_for_test();
    ctx.start_green_threads()
        .expect("start Green threads for owner-slab let");
    ctx.eval_str("(setq inhibit-quit t)")
        .expect("global inhibit-quit t");
    assert!(ctx.quit_requested.load_global_quit_flags().inhibit_quit);

    // Bind `(let ((inhibit-quit t)) ...)` via specbind, then trigger `set_inhibit_quit_value(NIL)`
    // (as ForceQuit does) and verify the global mirror STILL reflects canonical `t`!
    let sym = ctx.inhibit_quit_symbol;
    let saved_spec = ctx.specpdl.len();
    ctx.specbind_resolved(sym, Value::T)
        .expect("let-bind inhibit-quit t");
    ctx.set_inhibit_quit_value(Value::NIL);
    assert!(
        ctx.quit_requested.load_global_quit_flags().inhibit_quit,
        "F2: ForceQuit writing a let-bound inhibit-quit slot must NOT clear global_quit_flags.inhibit_quit"
    );
    assert!(
        !ctx.is_inhibit_quit_live(),
        "live let-bound inhibit-quit must become nil after ForceQuit"
    );
    ctx.unbind_to(saved_spec);
    assert!(
        ctx.is_inhibit_quit_live(),
        "after unwinding let, canonical global inhibit-quit must remain t"
    );
    assert!(ctx.quit_requested.load_global_quit_flags().inhibit_quit);
    ctx.set_inhibit_quit_value(Value::NIL);
    ctx.green_teardown();
}

/// `#21794` F3 (LOW): Presses spent on controlling-TTY emergency escape MUST
/// NOT advance `force_quit_count` (even when `inhibit-quit` is `nil`).
#[test]
fn p2a_f3_controlling_tty_escape_does_not_advance_force_quit_count() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ESCAPES: AtomicUsize = AtomicUsize::new(0);
    fn accept_escape(_ctx: &mut Context) -> bool {
        ESCAPES.fetch_add(1, Ordering::SeqCst);
        true
    }
    ESCAPES.store(0, Ordering::SeqCst);

    crate::test_utils::with_unit_tty_emergency_escape_hook(accept_escape, || {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        ctx.quit_requested.clear();
        // Prime raw `quit-flag = t` and `force_quit_count = 1`, with `inhibit-quit = nil`.
        ctx.record_quit_interrupts(1);
        assert_eq!(ctx.quit_requested.force_quit_count_for_test(), 1);

        // Now a 2nd C-g arrives while `quit-flag` is already non-nil on a controlling TTY:
        // `maybe_quit()` must invoke emergency escape, consume 1 press, and NOT advance
        // `force_quit_count` past 1!
        ctx.quit_requested.request();
        let _ = ctx
            .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result);
        assert_eq!(
            ESCAPES.load(Ordering::SeqCst),
            1,
            "controlling-TTY emergency escape must run for 2nd press"
        );
        assert_eq!(
            ctx.quit_requested.force_quit_count_for_test(),
            1,
            "F3: press spent on controlling-TTY emergency escape must NOT advance force_quit_count"
        );
        ctx.quit_requested.clear();
        ctx.set_quit_flag_value(Value::NIL);
    });
}

/// `#21794` F6 (MEDIUM): Main with `(setq-local inhibit-quit t)` receiving 3
/// `C-g` presses quits via ForceQuit, keeps `(local-variable-p 'inhibit-quit)`
/// == `t`, sets the buffer-local value to `nil`, and leaves `(default-value
/// 'inhibit-quit)` untouched.
#[test]
fn p2a_f6_main_buffer_local_inhibit_quit_force_quit_keeps_local_and_sets_nil() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.eval_str(
        r#"(progn
             (set-default 'inhibit-quit 'default-kept)
             (setq p2a-f6-buf (get-buffer-create " *p2a-f6-main*"))
             (set-buffer p2a-f6-buf)
             (set (make-local-variable 'inhibit-quit) t))"#,
    )
    .expect("setup buffer-local inhibit-quit on Main");
    assert!(ctx.is_inhibit_quit_live());

    // 1st and 2nd C-g: inhibited, must not quit.
    ctx.quit_requested.request_n(2);
    assert!(
        ctx.maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
            .is_ok()
    );
    assert!(ctx.is_inhibit_quit_live());

    // 3rd C-g: ForceQuit sets buffer-local value to nil (keeping binding) and signals quit!
    ctx.quit_requested.request();
    let quit_res = ctx
        .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
        .and_then(crate::emacs_core::eval::QuitOutcome::into_result);
    assert!(
        quit_res
            .as_ref()
            .err()
            .and_then(|f| f.as_signal())
            .is_some_and(|s| s.symbol_name() == "quit"),
        "F6: 3rd C-g on Main buffer-local inhibit-quit must signal quit, got {quit_res:?}"
    );

    let post = ctx
        .eval_str(
            r#"(save-current-buffer
                 (set-buffer p2a-f6-buf)
                 (list (local-variable-p 'inhibit-quit)
                       inhibit-quit
                       (default-value 'inhibit-quit)))"#,
        )
        .expect("inspect post-ForceQuit state");
    assert_eq!(
        crate::emacs_core::print::print_value(&post),
        "(t nil default-kept)",
        "F6: ForceQuit on buffer-local inhibit-quit must keep local-variable-p == t, set local to nil, leave default untouched"
    );
    ctx.quit_requested.clear();
    ctx.set_quit_flag_value(Value::NIL);
    ctx.eval_str("(set-default 'inhibit-quit nil)").unwrap();
}
