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
