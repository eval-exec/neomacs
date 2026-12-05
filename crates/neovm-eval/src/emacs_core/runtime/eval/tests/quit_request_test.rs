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
    let err = ctx.maybe_quit().expect_err("the drain signals quit");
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
    ctx.maybe_quit()
        .expect("two C-g presses must still respect inhibit-quit");
    assert!(ctx.quit_requested.is_requested());
    assert!(ctx.raw_quit_flag_value().is_nil());
    assert_eq!(ctx.quit_flag_value(), Value::T);
    assert_eq!(ctx.eval_str("quit-flag").unwrap(), Value::T);
    assert!(ctx.inhibit_quit.is_truthy());

    // The third C-g clears inhibit-quit and signals quit.
    ctx.quit_requested.request();
    let err = ctx
        .maybe_quit()
        .expect_err("third C-g must clear inhibit-quit and signal quit");
    assert!(format!("{err:?}").contains("quit"), "{err:?}");
    assert!(ctx.inhibit_quit.is_nil());
    assert!(!ctx.quit_requested.is_requested());

    // After quit-flag is cleared, the count resets to 1 on the next C-g.
    ctx.set_variable("inhibit-quit", Value::T);
    ctx.quit_requested.request();
    ctx.maybe_quit()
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
        .maybe_quit()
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
    ctx.maybe_quit().expect("1st C-g respects inhibit-quit");
    assert!(ctx.inhibit_quit.is_truthy());

    ctx.record_quit_interrupts(1);
    ctx.maybe_quit().expect("2nd C-g respects inhibit-quit");
    assert!(ctx.inhibit_quit.is_truthy());

    ctx.record_quit_interrupts(1);
    let err = ctx
        .maybe_quit()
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
    ctx.maybe_quit()
        .expect("no leftover quit after keyboard C-g under inhibit-quit");

    // Ordering B: maybe_quit runs under inhibit-quit before keyboard input runs.
    // Under #18052, maybe_quit does NOT drain `quit_requested` while
    // `inhibit-quit` is non-nil; `request_quit_from_keyboard_input` consumes
    // the single pending bridge press once.
    ctx.quit_requested.request();
    ctx.maybe_quit()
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
        ctx.maybe_quit().expect("inhibit-quit must remain active");
        ctx.request_quit_from_keyboard_input();
        ctx.clear_quit_flag_after_read_char_under_inhibit_quit();
        ctx.maybe_quit()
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
        .maybe_quit()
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
    ctx.maybe_quit()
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
        neovm_value::quit::install_quit_requested_tls(req_for_c2.clone());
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
        ctx.maybe_quit().is_err(),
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
    ctx.maybe_quit()
        .expect("2nd C-g under inhibit-quit must not clear inhibit-quit");
    assert!(ctx.inhibit_quit.is_truthy());

    ctx.quit_requested.request();
    assert!(
        ctx.maybe_quit().is_err(),
        "3rd C-g must hit force_quit_count == 3 and break out of inhibit-quit"
    );
    assert!(ctx.inhibit_quit.is_nil());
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
        .maybe_quit()
        .expect_err("maybe_quit must throw throw-on-input tag");
    assert!(matches!(
        flow.kind(),
        neovm_value::error::FlowRef::Throw { .. }
    ));
    ctx.maybe_quit()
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
    ctx.maybe_quit()
        .expect("F4: press 2 (total 2) must not yet clear inhibit-quit");
    assert!(ctx.inhibit_quit.is_truthy());

    ctx.quit_requested.request();
    assert!(
        ctx.maybe_quit().is_err(),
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
        ctx.maybe_quit().is_err(),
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
