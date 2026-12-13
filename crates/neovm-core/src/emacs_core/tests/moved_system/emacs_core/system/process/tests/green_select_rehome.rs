#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Green select tests that need the system wait loop and process backend.
//!
//! They used to live in neovm-eval, which cannot name this crate. The
//! fine-timeout assertion calls `WaitContextExt::wait_until`, and the connect
//! test calls the system process setters. The assertions are the ones the
//! eval tests had.

use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::print::print_value;
use neovm_system::emacs_core::process::SystemProcessExt;
use neovm_system::emacs_core::wait::WaitContextExt;
use neovm_value::error::{EvalResult, LispCondition, signal};
use neovm_value::value::Value;
use std::io::Write;
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn eval_print(context: &mut Context, source: &str) -> String {
    match context.eval_str(source) {
        Ok(value) => print_value(&value),
        Err(neovm_value::error::EvalError::Signal { symbol, data, .. }) => format!(
            "ERR {} {}",
            neovm_value::intern::resolve_sym(symbol),
            print_value(&Value::list(data))
        ),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn green_context() -> Context {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    neovm_eval::emacs_core::jit::force_jit_off_for_test(true);
    let mut context = crate::emacs_core::eval_hook_installers::new_context();
    context.set_green_threading_mode_at_construction_for_test();
    context
}

fn write_ready_after_park(
    listener: TcpListener,
    parked: mpsc::Receiver<()>,
    ack: mpsc::Sender<()>,
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    let poller = polling::Poller::new()?;
    // SAFETY: listener remains owned here until after the local poller is
    // deleted; no descriptor can be closed or replaced concurrently.
    unsafe {
        poller.add(&listener, polling::Event::readable(1))?;
    }
    let mut events = polling::Events::new();
    poller.wait(&mut events, Some(Duration::from_secs(5)))?;
    if !events.iter().any(|event| event.key == 1 && event.readable) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "Green peer never connected",
        ));
    }
    let (mut stream, _) = listener.accept()?;
    poller.delete(&listener)?;
    parked.recv_timeout(Duration::from_secs(5)).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "actual Main Select witness missing",
        )
    })?;
    stream.write_all(b"ready")?;
    ack.send(()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "park owner did not retain its write ACK",
        )
    })?;
    Ok(())
}

/// Writable :nowait completion must be decoded after an idle scheduler
/// wake. A readable-only broad poll skips a process still in `connect`.
#[test]
fn writable_connect_readiness_survives_a_green_select_with_a_yielding_peer() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut ev = green_context();
    let setup = format!(
        r#"(progn
      (setq g3f-connect-stop nil g3f-connect-open nil g3f-connect-output nil
            g3f-connect-open-count 0)
      (setq g3f-connect-process
        (make-network-process :name "g3f-connect" :host "127.0.0.1"
          :service {port} :family 'ipv4 :nowait t :noquery t
          :sentinel (lambda (process event)
                      (if (string-equal event "open\n")
                        (setq g3f-connect-open-count (1+ g3f-connect-open-count)
                              g3f-connect-open (process-status process))))
          :filter (lambda (_process text) (setq g3f-connect-output text))))
      (setq g3f-connect-initial (process-status g3f-connect-process)))"#
    );
    ev.eval_str(&setup)
        .expect("create the original real pending TCP connect");
    let process = ev
        .eval_symbol("g3f-connect-process")
        .expect("pending process")
        .as_process_id()
        .expect("actual ProcessId");
    let (parked, ack, completion, wake) =
        neovm_eval::test_support::authority::arm_main_connect_select_park_for_test(
            &mut ev, process,
        );
    let (writable_tx, writable_rx) = mpsc::channel();
    ev.processes_mut()
        .after_next_native_connect_writable_for_test(process, move |event| {
            let _ = writable_tx.send(event);
        });
    let (release, until_finished) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let result = (|| -> std::io::Result<()> {
            write_ready_after_park(listener, parked, ack)?;
            match until_finished.recv_timeout(Duration::from_secs(5)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "evaluator did not release its Green peer",
                )),
            }
        })();
        if result.is_err() {
            wake();
        }
        result
    });
    let source = r#"(let* ((p g3f-connect-process)
             (initial g3f-connect-initial)
             (th (make-thread (lambda ()
                   (while (null g3f-connect-stop) (thread-yield))))))
        (unwind-protect
            (progn
              (let ((tries 0))
                (while (and (null g3f-connect-output) (< tries 20))
                  (setq tries (1+ tries))
                  (accept-process-output p 0.05)))
              (list initial g3f-connect-open g3f-connect-output))
          (setq g3f-connect-stop t)
          (thread-join th)
          (delete-process p)))"#;
    let result = eval_print(&mut ev, source);
    drop(release);
    let server_result = server.join().expect("Green connect peer owner joined");
    let parked_result = completion.recv_timeout(Duration::from_secs(5));
    let native_writable = writable_rx.recv_timeout(Duration::from_secs(5));
    assert_eq!(result, "(connect open \"ready\")");
    server_result.expect("actual parked-connect output release");
    assert_eq!(
        parked_result.expect("actual pending-connect park/write ACK"),
        Ok(())
    );
    let native_writable =
        native_writable.expect("real backend writable event for the pending connect");
    assert_eq!(native_writable.process(), process);
    assert_eq!(native_writable.owner(), std::thread::current().id());
    assert_eq!(eval_print(&mut ev, "g3f-connect-open-count"), "1");
}

#[cfg(feature = "jit")]
fn require_native() -> Result<(), neovm_value::error::Flow> {
    if neovm_eval::test_support::authority::native_depth_for_test() == 0 {
        return Err(signal(
            LispCondition::Error,
            vec![Value::string(
                "F5 witness was reached without a compiled native frame",
            )],
        ));
    }
    Ok(())
}

#[cfg(feature = "jit")]
fn native_witness(context: &mut Context) -> EvalResult {
    require_native()?;
    let count = context
        .visible_variable_value_or_nil("f5-jit-witness-count")
        .as_int()
        .unwrap_or_default();
    context.set_variable("f5-jit-witness-count", Value::fixnum(count + 1));
    Ok(Value::T)
}

#[cfg(feature = "jit")]
fn native_select_fine_timeout(context: &mut Context) -> EvalResult {
    native_witness(context)?;
    // Exclude compilation and the first witness from the floor measurement.
    // Switched is this continuation's proof that a real Select park occurred,
    // even if a notification legitimately made it Runnable before main ran.
    let duration = Duration::from_millis(50);
    let started = Instant::now();
    let deadline = started + duration;
    if !matches!(
        context.green_select_switch(duration)?,
        neovm_eval::emacs_core::eval::SelectTurn::Switched
    ) {
        return Err(signal(
            LispCondition::Error,
            vec![Value::string(
                "compiled worker did not traverse the Select park",
            )],
        ));
    }
    // Readiness may return Select early. Retry the original fine deadline;
    // never restart its duration or mistake activity for timeout completion.
    context.wait_until(deadline)?;
    let elapsed = started.elapsed();
    native_witness(context)?;
    if elapsed < Duration::from_millis(50) {
        return Err(signal(
            LispCondition::Error,
            vec![Value::string(
                "compiled Green select returned before its fine timeout",
            )],
        ));
    }
    Ok(Value::fixnum(
        elapsed.as_nanos().min(i64::MAX as u128) as i64
    ))
}

#[cfg(feature = "jit")]
fn worker_native_select_timeout(context: &mut Context) -> EvalResult {
    struct RestoreProfitGate;
    impl Drop for RestoreProfitGate {
        fn drop(&mut self) {
            neovm_eval::test_support::authority::force_profit_gate_for_test(true);
        }
    }
    neovm_eval::test_support::authority::force_profit_gate_for_test(false);
    let _restore = RestoreProfitGate;
    context.apply0(Value::symbol("f5-native-select-leaf"))
}

#[cfg(feature = "jit")]
fn install_native_select_leaf(context: &mut Context) {
    use neovm_eval::emacs_core::subr::SubrSpec;
    use neovm_eval::test_support::authority::{
        jit_mark_hot_for_test, seal_hand_assembled_ops_for_test,
    };
    use neovm_value::value::LambdaParams;

    context.register_subr(SubrSpec::fixed0(
        "f5-native-select-wait",
        native_select_fine_timeout,
    ));
    context.register_subr(SubrSpec::fixed0(
        "f5-native-select-worker",
        worker_native_select_timeout,
    ));
    context.register_subr(SubrSpec::fixed0("f5-jit-witness", native_witness));
    let mut function =
        crate::emacs_core::bytecode::ByteCodeFunction::new(LambdaParams::simple(Vec::new()));
    function.set_lexical(true);
    function.set_ops(vec![
        crate::emacs_core::bytecode::Op::Constant(0),
        crate::emacs_core::bytecode::Op::Call(0),
        crate::emacs_core::bytecode::Op::Return,
    ]);
    function.set_constants(vec![Value::symbol("f5-native-select-wait")].into());
    function.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(16));
    seal_hand_assembled_ops_for_test(&mut function);
    jit_mark_hot_for_test(&function);
    let symbol = neovm_value::intern::intern("f5-native-select-leaf");
    context.with_obarray_mut(|mut obarray| {
        obarray.set_symbol_function_id(symbol, Value::make_bytecode(function))
    });
}

/// The same descriptor publication reaches main when every other Green
/// owner has exited. The writer requires the actual Select witness before
/// writing; a Baton-held ordinary backend block cannot satisfy that gate.
///
/// Re-homed from neovm-eval's `green_switch_test.rs`: `make-network-process`
/// is a system-owned subr, so the row can only execute where the production
/// process backend is installed. The assertions are the ones the eval test
/// had; the park gate is armed through the eval test-support fences.
#[test]
fn fd_readiness_wakes_a_green_select_without_a_ready_peer() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut ev = green_context();
    let connect = format!(
        r#"(progn
          (thread-join (make-thread (lambda () nil)))
          (setq s2r3-no-peer-output nil)
          (setq s2r3-no-peer-process
            (make-network-process :name "s2r3-no-peer" :host "127.0.0.1"
              :service {port} :noquery t
              :filter (lambda (_p text) (setq s2r3-no-peer-output text))))
          'connected)"#
    );
    assert_eq!(eval_print(&mut ev, &connect), "connected");
    assert!(neovm_eval::test_support::authority::main_select_peers_blocked_for_test(&mut ev));
    let (parked, ack, completion, wake) =
        neovm_eval::test_support::authority::arm_main_ordinary_select_park_for_test(&mut ev);
    // The writer keeps the accepted stream open until the evaluator is done,
    // standing in for the original test's held `stream` value.
    let (release, until_finished) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let result = (|| -> std::io::Result<()> {
            write_ready_after_park(listener, parked, ack)?;
            match until_finished.recv_timeout(Duration::from_secs(5)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "evaluator did not release its Green peer",
                )),
            }
        })();
        if result.is_err() {
            wake();
        }
        result
    });
    let selected = ev.green_select_switch(Duration::from_secs(30));
    assert_eq!(
        completion
            .recv_timeout(Duration::from_secs(5))
            .expect("actual Select/write acknowledgement"),
        Ok(())
    );
    assert!(matches!(
        selected,
        Ok(neovm_eval::emacs_core::eval::SelectTurn::Switched)
    ));
    assert_eq!(
        eval_print(
            &mut ev,
            "(progn
               (accept-process-output s2r3-no-peer-process 0)
               s2r3-no-peer-output)"
        ),
        "\"ready\""
    );
    assert_eq!(
        eval_print(&mut ev, "(delete-process s2r3-no-peer-process)"),
        "nil"
    );
    drop(release);
    server
        .join()
        .expect("descriptor writer joined")
        .expect("descriptor bytes published after canonical park");
}

/// Compiled Green select keeps its fine deadline while the peer is idle.
#[test]
#[cfg(feature = "jit")]
fn green_jit_switch_native_select_keeps_its_fine_timeout_while_idle() {
    struct RestoreProfitGate;
    impl Drop for RestoreProfitGate {
        fn drop(&mut self) {
            neovm_eval::test_support::authority::force_profit_gate_for_test(true);
        }
    }
    crate::test_utils::init_test_tracing();
    neovm_eval::emacs_core::jit::force_jit_off_for_test(false);
    assert!(neovm_eval::emacs_core::jit::jit_runtime_enabled());
    neovm_eval::test_support::authority::force_profit_gate_for_test(false);
    let _restore = RestoreProfitGate;
    let mut context = crate::emacs_core::eval_hook_installers::new_context();
    context.set_green_threading_mode_at_construction_for_test();
    context.set_lexical_binding(true);
    // This test targets the normal owned poller, not its degraded fallback.
    assert!(context.processes().green_select_handle().is_some());
    context
        .eval_str("(setq f5-jit-witness-count 0)")
        .expect("witness counter");
    install_native_select_leaf(&mut context);
    context
        .eval_str("(setq noninteractive t timer-list nil timer-idle-list nil)")
        .unwrap();
    context
        .eval_str("(setq f5-native-select-thread (make-thread #'f5-native-select-worker))")
        .unwrap();
    // Main remains Runnable during this handoff, so the worker must
    // traverse Select. In the quiet case main's subsequent join leaves
    // only its deadline ready, and pick_next uses the owned idle poller.
    // Notifications may legitimately make the worker Runnable sooner;
    // its own Switched result is the authoritative traversal proof.
    let first_turn = context.eval_str("(thread-yield)");
    let health_before_join = context
        .eval_str(
            "(list (thread-live-p f5-native-select-thread)
                   (thread-last-error f5-native-select-thread) f5-jit-witness-count)",
        )
        .map(|value| print_value(&value));
    let joined = context.eval_str("(thread-join f5-native-select-thread)");
    let health_after_join = context
        .eval_str(
            "(list (thread-live-p f5-native-select-thread)
                   (thread-last-error f5-native-select-thread) f5-jit-witness-count)",
        )
        .map(|value| print_value(&value));
    // Assert only after joining: a self-signalled worker must fail via its
    // last-error, not look like a successful nil-valued sleep. No upper
    // timing bound is imposed; scheduling delays may make the wait late.
    assert!(first_turn.unwrap().is_nil());
    assert_eq!(health_before_join.unwrap(), "(t nil 1)");
    assert!(
        joined
            .unwrap()
            .as_int()
            .is_some_and(|nanoseconds| nanoseconds >= 50_000_000)
    );
    assert_eq!(health_after_join.unwrap(), "(nil nil 2)");
    assert_eq!(
        neovm_eval::test_support::authority::native_depth_for_test(),
        0
    );
}

/// Task #222 (Neomacs-internal; GNU has no parallel thread creator):
/// An opt-in parallel owner calling `accept-process-output` on a live network
/// process must handle both zero-timeout (`SelectTurn::Block`) and bounded wait
/// with early OS I/O readiness wake while Main is blocked in `thread-join`.
#[test]
fn task222_parallel_owner_accept_process_output_wakes_early_and_handles_zero_timeout() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
    let port = listener.local_addr().expect("listener addr").port();
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        std::thread::sleep(Duration::from_millis(40));
        stream.write_all(b"hello-from-par")?;
        stream.flush()?;
        Ok(())
    });

    let mut context = crate::test_utils::new_green_context();
    assert!(
        context.processes().green_select_handle().is_some(),
        "test requires the real Green OS select poller"
    );
    let started = Instant::now();
    let form = format!(
        r#"(let ((th (neomacs-make-parallel-thread
                      (lambda ()
                        (let* ((acc "")
                               (proc (make-network-process
                                      :name "t222-net"
                                      :host "127.0.0.1"
                                      :service {port}
                                      :family 'ipv4
                                      :noquery t
                                      :filter (lambda (_p chunk)
                                                (setq acc (concat acc chunk))))))
                          ;; Zero-timeout path (`SelectTurn::Block(ZERO)`).
                          (accept-process-output proc 0)
                          ;; Bounded wait must wake promptly on socket readiness,
                          ;; not wait out the full 3.0s timeout.
                          (while (and (string-equal acc "")
                                      (eq (process-status proc) 'open))
                            (accept-process-output proc 3.0))
                          (delete-process proc)
                          acc))
                      "t222-accept-proc")))
             (list (neomacs-thread-parallel-p th)
                   (thread-join th)
                   (thread-last-error th)))"#
    );
    let out = eval_print(&mut context, &form);
    let elapsed = started.elapsed();
    server.join().expect("server thread").expect("server write");
    assert_eq!(out, r#"(t "hello-from-par" nil)"#);
    assert!(
        elapsed >= Duration::from_millis(30) && elapsed < Duration::from_secs(2),
        "accept-process-output inside parallel owner missed early OS readiness wake: elapsed={elapsed:?}"
    );
}

/// Task #222 (Neomacs-internal; GNU has no parallel thread creator):
/// `sit-for` (from `subr.el`, routing through `sleep-for` / `read-event` /
/// `green_select_switch`) inside an opt-in parallel owner must succeed without
/// hard-erroring.
#[test]
fn task222_parallel_owner_sit_for_succeeds() {
    let mut context = crate::test_utils::runtime_startup_context();
    let out = eval_print(
        &mut context,
        r#"(let ((th (neomacs-make-parallel-thread
                      (lambda () (sit-for 0.03))
                      "t222-sit-for")))
             (list (neomacs-thread-parallel-p th)
                   (thread-join th)
                   (thread-last-error th)))"#,
    );
    assert_eq!(out, "(t t nil)");
}

/// Task #222 deterministic row (d) at the `neovm-system` wait-funnel seam:
/// under `switch_refusal` (`gc_inhibit_depth > 0` via `define-hash-table-test`),
/// `accept-process-output` inside an admitted parallel owner takes
/// `SelectTurn::Block` in `wait/mod.rs` without falling into Sim
/// `Flow::thread_blocked` or `sim_release_point`.
#[test]
fn task222_parallel_owner_switch_refusal_select_never_hits_sim_release_point() {
    let mut context = crate::test_utils::new_green_context();
    let out = eval_print(
        &mut context,
        r#"(progn
             (define-hash-table-test 't222-sys-inhibit-test
               (lambda (a b)
                 (accept-process-output nil 0.005)
                 (equal a b))
               #'sxhash-equal)
             (let ((th (neomacs-make-parallel-thread
                        (lambda ()
                          (let ((ht (make-hash-table :test 't222-sys-inhibit-test)))
                            (puthash 'k1 99 ht)
                            (accept-process-output nil 0)
                            (list (gethash 'k1 ht) 'ok)))
                        "t222-sys-det-d")))
               (list (neomacs-thread-parallel-p th)
                     (thread-join th)
                     (thread-last-error th))))"#,
    );
    assert_eq!(out, "(t (99 ok) nil)");
}

/// Task #222 Blocker 1 live regression: Main holds `NativePollLease(NativeMain)`
/// across `(sleep-for 0.10)` (releasing `WorldTurn` while parked and reacquiring
/// `WorldTurn` before dropping `NativePollLease`) while an admitted parallel
/// owner holds `WorldTurn` inside a `switch_refusal` (`gc_inhibit_depth > 0`)
/// and runs `(accept-process-output nil 0.02)` (`SelectTurn::Block(20ms)` ->
/// `ProcessWaitBackend::wait_for_events(20ms)`). Must complete cleanly with
/// ZERO AB-BA deadlock.
#[test]
fn task222_main_native_sleep_and_parallel_switch_refusal_no_ab_ba_deadlock() {
    let mut context = crate::test_utils::new_green_context();
    assert!(
        context.processes().green_select_handle().is_some(),
        "test requires the real Green OS select poller"
    );
    let dir = tempfile::tempdir().expect("tempdir for deterministic handoff flag");
    let flag_path = dir.path().join("main-parked");
    let flag_path_bg = flag_path.clone();
    let flag_str = flag_path.to_string_lossy().replace('\\', "\\\\");

    // Deterministically synchronize via `arm_main_ordinary_select_park_for_test`
    // so the parallel owner enters `switch_refusal` -> `accept-process-output`
    // ONLY after Main is parked inside `MainNative` holding `NativePollLease(NativeMain)`.
    let (parked, ack, completion, wake) =
        neovm_eval::test_support::authority::arm_main_ordinary_select_park_for_test(&mut context);
    let coordinator = std::thread::spawn(move || -> std::io::Result<()> {
        parked
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "Main never parked"))?;
        std::fs::write(&flag_path_bg, b"go")?;
        ack.send(()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Main dropped ack receiver")
        })?;
        Ok(())
    });

    let started = Instant::now();
    let form = format!(
        r#"(progn
             (define-hash-table-test 't222-ab-ba-test
               (lambda (a b)
                 (accept-process-output nil 0.02)
                 (equal a b))
               #'sxhash-equal)
             (setq t222-ab-ba-par
                   (neomacs-make-parallel-thread
                    (lambda ()
                      ;; Wait until `arm_main_ordinary_select_park_for_test`
                      ;; confirms Main holds `NativePollLease(NativeMain)`.
                      (while (null (file-exists-p "{flag_str}"))
                        (thread-yield))
                      (let ((ht (make-hash-table :test 't222-ab-ba-test)))
                        (puthash 'k1 123 ht)
                        (list (gethash 'k1 ht) 'done)))
                    "t222-ab-ba"))
             ;; Main enters `MainNative` (`NativePollLease(NativeMain)` held
             ;; across `WorldTurn` release + `reacquire()`).
             (sleep-for 0.12)
             (list (neomacs-thread-parallel-p t222-ab-ba-par)
                   (thread-join t222-ab-ba-par)
                   (thread-last-error t222-ab-ba-par)))"#
    );
    let out = eval_print(&mut context, &form);
    let elapsed = started.elapsed();
    let coord_res = coordinator.join().expect("coordinator thread");
    if coord_res.is_err() {
        wake();
    }
    coord_res.expect("Main parked in MainNative");
    assert_eq!(
        completion
            .recv_timeout(Duration::from_secs(5))
            .expect("Main select-park completion"),
        Ok(())
    );
    assert_eq!(out, "(t (123 done) nil)");
    assert!(
        elapsed < Duration::from_secs(2),
        "MainNative + parallel switch_refusal must not AB-BA deadlock: elapsed={elapsed:?}"
    );
}

/// Regression for Task #222 (`WaitProcessService::PollContended` writable path):
/// while Main is deterministically parked in `MainNative` holding
/// `NativePollLease(NativeMain)`, a parallel owner under `switch_refusal`
/// creates a `:nowait` TCP connection and polls it via `accept-process-output`.
/// Because `wait_for_backend_events` returns `None` under poller contention,
/// `WaitProcessService::PollContended` must advance the `:nowait` TCP connect
/// completion and read the peer's reply without stalling until Main wakes.
#[test]
fn task222_parallel_owner_nowait_connect_completes_under_contended_poller() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
    let port = listener.local_addr().expect("listener addr").port();
    let mut context = crate::test_utils::new_green_context();
    assert!(
        context.processes().green_select_handle().is_some(),
        "test requires the real Green OS select poller"
    );
    let dir = tempfile::tempdir().expect("tempdir for deterministic handoff flag");
    let flag_path = dir.path().join("main-parked");
    let flag_path_bg = flag_path.clone();
    let flag_str = flag_path.to_string_lossy().replace('\\', "\\\\");

    let (parked, ack, completion, wake) =
        neovm_eval::test_support::authority::arm_main_ordinary_select_park_for_test(&mut context);
    let (release, until_finished) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        parked
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "Main never parked"))?;
        std::fs::write(&flag_path_bg, b"go")?;
        ack.send(()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Main dropped ack receiver")
        })?;
        let (mut stream, _) = listener.accept()?;
        stream.write_all(b"pong")?;
        stream.flush()?;
        match until_finished.recv_timeout(Duration::from_secs(5)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "evaluator did not release server",
            )),
        }
    });

    let started = Instant::now();
    let form = format!(
        r#"(progn
             (setq t222-nw-open nil t222-nw-out nil t222-nw-init nil)
             (define-hash-table-test 't222-nw-test
               (lambda (a b)
                 (let ((p (make-network-process
                            :name "t222-nw-client" :host "127.0.0.1"
                            :service {port} :family 'ipv4 :nowait t :noquery t
                            :sentinel (lambda (proc ev)
                                        (if (string-equal ev "open\n")
                                          (setq t222-nw-open (process-status proc))))
                            :filter (lambda (_proc text)
                                      (setq t222-nw-out text)))))
                   (setq t222-nw-init (process-status p))
                   (unwind-protect
                       (let ((tries 0))
                         (while (and (null t222-nw-out) (< tries 25))
                           (setq tries (1+ tries))
                           (accept-process-output p 0.02)))
                     (delete-process p)))
                 (equal a b))
               #'sxhash-equal)
             (setq t222-nw-par
                   (neomacs-make-parallel-thread
                    (lambda ()
                      (while (null (file-exists-p "{flag_str}"))
                        (thread-yield))
                      (let ((ht (make-hash-table :test 't222-nw-test)))
                        (puthash 'k1 7 ht)
                        (list (gethash 'k1 ht) t222-nw-init t222-nw-open t222-nw-out)))
                    "t222-nw"))
             (sleep-for 0.25)
             (list (neomacs-thread-parallel-p t222-nw-par)
                   (thread-join t222-nw-par)
                   (thread-last-error t222-nw-par)))"#
    );
    let out = eval_print(&mut context, &form);
    let elapsed = started.elapsed();
    drop(release);
    let server_res = server.join().expect("server thread");
    if server_res.is_err() {
        wake();
    }
    server_res.expect("Main parked and server accepted :nowait connect");
    assert_eq!(
        completion
            .recv_timeout(Duration::from_secs(5))
            .expect("Main select-park completion"),
        Ok(())
    );
    assert_eq!(out, "(t (7 connect open \"pong\") nil)");
    assert!(
        elapsed < Duration::from_secs(2),
        "contended-poller :nowait connect must complete cleanly: elapsed={elapsed:?}"
    );
}
