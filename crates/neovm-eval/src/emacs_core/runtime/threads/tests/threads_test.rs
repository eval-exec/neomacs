use super::super::eval::Context;
use super::*;
use neovm_value::error::{FlowKind, FlowRef, FlowResultExt};
use neovm_value::gc_trace::GcTrace;
use neovm_value::heap_types::LispString;

fn retained_name_survives_gc(factory: &str, getter: &str) {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.eval_str(&format!("(setq retained-name-object {factory})"))
        .unwrap();
    let name = ctx
        .eval_str(&format!("({getter} retained-name-object)"))
        .unwrap();
    let mut plists = Vec::new();
    name.as_lisp_string()
        .unwrap()
        .intervals()
        .for_each_root(|plist| plists.push(plist));
    assert!(!plists.is_empty());
    for _ in 0..3 {
        ctx.gc_collect_exact();
        for &plist in &plists {
            assert!(
                ctx.tagged_heap.owns_heap_value_for_test(plist),
                "{getter} retained a reclaimed name interval plist"
            );
        }
    }
    let face = ctx
        .eval_str(&format!(
            "(get-text-property 0 'face ({getter} retained-name-object))"
        ))
        .unwrap();
    assert_eq!(
        crate::emacs_core::print::print_value(&face),
        "(retained-face)"
    );
}

#[test]
fn gc_preserves_thread_name_interval_plists() {
    retained_name_survives_gc(
        "(make-thread (lambda () nil) (propertize \"thread name\" 'face '(retained-face)))",
        "thread-name",
    );
}

#[test]
fn gc_preserves_mutex_name_interval_plists() {
    retained_name_survives_gc(
        "(make-mutex (propertize \"mutex name\" 'face '(retained-face)))",
        "mutex-name",
    );
}

#[test]
fn gc_preserves_condition_variable_name_interval_plists() {
    retained_name_survives_gc(
        "(make-condition-variable (make-mutex) (propertize \"condition name\" 'face '(retained-face)))",
        "condition-name",
    );
}

#[test]
fn thread_current_buffer_survives_gc_through_registry_seed() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let buffer_id = ctx.edit.buffers.create_buffer("thread-current-buffer-root");
    let canonical = Value::make_buffer(buffer_id);
    let thread_id = ctx.threads.current_thread_id();
    assert!(
        ctx.threads
            .set_thread_current_buffer(thread_id, Some(buffer_id))
    );

    let mut roots = Vec::new();
    ctx.threads.trace_roots(&mut roots);
    assert!(
        roots.iter().all(|root| root.bits() != canonical.bits()),
        "thread root walk must not re-root or allocate the current buffer"
    );

    assert_eq!(
        ctx.threads.thread_current_buffer(thread_id),
        Some(buffer_id)
    );

    ctx.gc_collect_exact();

    let seeded = ctx
        .tagged_heap
        .buffer_value(buffer_id)
        .expect("buffer registry seed keeps the canonical object");
    assert_eq!(seeded.bits(), canonical.bits());
    assert!(ctx.tagged_heap.owns_heap_value_for_test(seeded));
}

/// Native thread bookkeeping changes no Lisp edge. Exercise the real World
/// manager with SATB armed but no marker thread, so a misplaced bulk barrier
/// leaves a deterministic preimage in both GEN1 and GEN0. The independent
/// remembered log and allocation debt must also remain unchanged.
#[test]
fn p15_native_thread_updates_do_not_record_lisp_writes() {
    let mut ctx = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    ctx.gc_collect_exact();
    let buffer = ctx.edit.buffers.create_buffer("p15-native-state");
    let child = Value::vector(vec![Value::fixnum(25)]);
    let native = ctx.threads.create_thread(child, ThreadName::UNNAMED);
    ctx.gc_collect_exact();
    let thread = ctx.threads.thread_handle(native).unwrap();
    assert!(ctx.tagged_heap.owns_heap_value_for_test(thread));
    assert!(ctx.tagged_heap.owns_heap_value_for_test(child));

    // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
    unsafe {
        neovm_value::test_support::authority::set_concurrent_active_for_test(
            &mut *ctx.tagged_heap,
            true,
        );
    };
    let before_satb = unsafe {
        // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
        neovm_value::test_support::authority::take_satb_shared_for_test(&mut *ctx.tagged_heap)
    };
    let before_remset = ctx.tagged_heap.remembered_log_len_for_test();
    let before_debt = ctx.tagged_heap.bytes_since_gc_exact();
    ctx.threads.start_thread(native);
    let changed = ctx.threads.set_thread_current_buffer(native, Some(buffer));
    let unchanged = ctx.threads.set_thread_current_buffer(native, Some(buffer));
    ctx.threads.mark_thread_exited(native);
    let native_satb = unsafe {
        // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
        neovm_value::test_support::authority::take_satb_shared_for_test(&mut *ctx.tagged_heap)
    };
    let after_remset = ctx.tagged_heap.remembered_log_len_for_test();
    let after_debt = ctx.tagged_heap.bytes_since_gc_exact();
    // Disarm before any assertion can panic or a later test collection runs.
    // SAFETY: serial unit fixture; no concurrent marker is running on this heap.
    unsafe {
        neovm_value::test_support::authority::set_concurrent_active_for_test(
            &mut *ctx.tagged_heap,
            false,
        );
    };

    assert!(before_satb.is_empty());
    assert!(changed && unchanged);
    assert!(
        native_satb.is_empty(),
        "native writes recorded Lisp preimages"
    );
    assert_eq!(after_remset, before_remset);
    assert_eq!(after_debt, before_debt);
    assert_eq!(ctx.threads.thread_current_buffer(native), Some(buffer));
    assert_eq!(
        ctx.threads
            .get_thread(native)
            .unwrap()
            .children()
            .function(),
        child
    );
    ctx.gc_collect_exact();
    assert!(ctx.tagged_heap.owns_heap_value_for_test(child));
    ctx.threads.discard_unstarted_thread(native);
}

// -- ThreadManager unit tests -------------------------------------------

#[test]
fn thread_manager_new_has_main_thread() {
    crate::test_utils::init_test_tracing();
    let mgr = ThreadManager::new();
    assert!(mgr.is_thread(0));
    assert_eq!(mgr.current_thread_id(), 0);
    assert!(mgr.thread_alive_p(0));
    assert!(
        mgr.thread_name(0)
            .expect("main thread is registered")
            .is_unnamed()
    );
    assert_eq!(mgr.thread_buffer_disposition(0), Some(Value::NIL));
}

#[test]
fn create_thread_assigns_unique_ids() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id1 = mgr.create_thread(
        Value::NIL,
        ThreadName::from_lisp(Value::string("t1")).expect("a string is a valid NAME"),
    );
    let id2 = mgr.create_thread(
        Value::NIL,
        ThreadName::from_lisp(Value::string("t2")).expect("a string is a valid NAME"),
    );
    assert_ne!(id1, id2);
    assert!(mgr.is_thread(id1));
    assert!(mgr.is_thread(id2));
    assert!(!mgr.is_thread(999));
}

#[test]
fn thread_lifecycle_created_running_finished() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_thread(Value::NIL, ThreadName::UNNAMED);
    assert_eq!(
        mgr.get_thread(id).unwrap().native().phase(),
        ThreadPhase::New
    );
    assert!(mgr.thread_alive_p(id));

    mgr.start_thread(id);
    assert_eq!(
        mgr.get_thread(id).unwrap().native().phase(),
        ThreadPhase::Active(RunState::Running)
    );
    assert!(mgr.thread_alive_p(id));

    mgr.finish_thread(id, Value::fixnum(42));
    assert_eq!(
        mgr.get_thread(id).unwrap().native().phase(),
        ThreadPhase::Completing(ThreadOutcome::Returned)
    );
    // GNU `thread_live_p` is false once `run_thread` clears `m_specpdl`
    // (src/thread.c:76, :822-823), which is before `thread-join`.
    assert!(!mgr.thread_alive_p(id));
    assert_eq!(mgr.thread_result(id).as_int(), Some(42));

    mgr.join_thread(id);
    assert!(!mgr.thread_alive_p(id));
}

#[test]
fn thread_signal_records_error() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_thread(Value::NIL, ThreadName::UNNAMED);
    mgr.start_thread(id);
    // GNU `Fthread_signal` (src/thread.c:993-1034) stores the pair and leaves
    // the thread live. The Lisp builtin passes `(ERROR-SYMBOL . DATA)`.
    mgr.signal_thread(
        id,
        Value::cons(Value::symbol("test-error"), Value::string("bad")),
    );
    assert_eq!(
        mgr.get_thread(id).unwrap().native().phase(),
        ThreadPhase::Active(RunState::Running)
    );
    assert!(mgr.thread_alive_p(id));
    assert!(mgr.has_pending_thread_signal(id));
}

#[test]
fn all_thread_ids_includes_main_and_created() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_thread(Value::NIL, ThreadName::UNNAMED);
    let ids = mgr.all_thread_ids();
    assert!(ids.len() >= 2);
    assert!(ids.contains(&0));
    assert!(ids.contains(&id));
}

#[test]
fn all_thread_ids_excludes_finished_thread() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_thread(Value::NIL, ThreadName::UNNAMED);
    let before_join = mgr.all_thread_ids();
    assert!(before_join.contains(&id));

    mgr.finish_thread(id, Value::fixnum(1));
    let after_finish = mgr.all_thread_ids();
    // Dead when the thread function returns, before join (src/thread.c:76,
    // :822-823). `all-threads` lists live threads only (:1146-1160).
    assert!(!after_finish.contains(&id));

    mgr.join_thread(id);
    let after_join = mgr.all_thread_ids();
    assert!(!after_join.contains(&id));
    assert!(after_join.contains(&0));
}

#[test]
fn thread_buffer_disposition_round_trips() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_thread(Value::NIL, ThreadName::UNNAMED);
    assert_eq!(mgr.thread_buffer_disposition(id), Some(Value::NIL));
    assert!(mgr.set_thread_buffer_disposition(id, Value::symbol("silently")));
    assert_eq!(
        mgr.thread_buffer_disposition(id),
        Some(Value::symbol("silently"))
    );
}

#[test]
fn thread_manager_tracks_current_buffer_and_blocker_state() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_thread(Value::NIL, ThreadName::UNNAMED);
    let buffer_id = neovm_edit::buffer::BufferId(99);
    assert!(mgr.set_thread_current_buffer(id, Some(buffer_id)));
    assert_eq!(mgr.thread_current_buffer(id), Some(buffer_id));
    assert!(mgr.set_thread_blocker(id, Value::symbol("test-blocker")));
    assert_eq!(mgr.thread_blocker(id), Some(Value::symbol("test-blocker")));
    assert!(mgr.clear_thread_blocker(id));
    assert_eq!(mgr.thread_blocker(id), Some(Value::NIL));
}

#[test]
fn last_error_get_and_cleanup() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    mgr.record_last_error(Value::symbol("oops"));

    let err = mgr.last_error(false);
    assert!(err.is_truthy());
    // Still there after no cleanup
    let err2 = mgr.last_error(true);
    assert!(err2.is_truthy());
    // Now gone
    let err3 = mgr.last_error(false);
    assert!(err3.is_nil());
}

// -- Mutex unit tests ---------------------------------------------------

#[test]
fn mutex_create_and_lookup() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr
        .create_mutex(Some(LispString::from_unibyte(b"my-lock".to_vec())))
        .expect("mutex creation");
    assert!(mgr.is_mutex(id));
    assert_eq!(
        mgr.mutex_name(id).and_then(|s| s.as_utf8_str()),
        Some("my-lock")
    );
    assert!(mgr.mutex_id_from_handle(&Value::fixnum(999)).is_none());
    let main = mgr.thread_handle(0).expect("main thread handle");
    assert!(mgr.mutex_id_from_handle(&main).is_none());
}

#[test]
fn mutex_lock_unlock_cycle() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_mutex(None).expect("mutex creation");
    assert_eq!(mgr.mutex_lock(id), MutexAcquisition::Acquired);
    assert_eq!(mgr.mutex_unlock(id), MutexRelease::Released);
    assert_eq!(mgr.mutex_unlock(id), MutexRelease::NotOwner);
}

#[test]
fn mutex_recursive_lock() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_mutex(None).expect("mutex creation");
    assert_eq!(mgr.mutex_lock(id), MutexAcquisition::Acquired);
    assert_eq!(mgr.mutex_lock(id), MutexAcquisition::Acquired);
    // lock_count is 2
    assert_eq!(mgr.mutex_unlock(id), MutexRelease::StillLocked);
    // Still locked (count=1)
    assert!(mgr.mutex_owned_by_current_thread(id));
    assert!(!mgr.mutex_free(id));
    assert_eq!(mgr.mutex_unlock_for_wait(id), Some(RecursionDepth::ONE));
    assert_eq!(
        mgr.mutex_relock_after_wait(id, RecursionDepth::ONE),
        MutexAcquisition::Acquired
    );
    assert_eq!(mgr.mutex_unlock(id), MutexRelease::Released);
    // Now fully unlocked
    assert!(mgr.mutex_free(id));
    assert!(!mgr.mutex_owned_by_current_thread(id));
}

#[test]
fn mutex_contended_lock_preserves_existing_owner() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let id = mgr.create_mutex(None).expect("mutex creation");
    assert_eq!(mgr.mutex_lock(id), MutexAcquisition::Acquired);

    let worker = mgr.create_thread(Value::NIL, ThreadName::UNNAMED);
    let saved = mgr.enter_thread(worker);
    assert_eq!(mgr.mutex_lock(id), MutexAcquisition::Blocked);
    mgr.restore_thread(saved);

    assert!(mgr.mutex_owned_by_current_thread(id));
    assert_eq!(mgr.mutex_unlock_for_wait(id), Some(RecursionDepth::ONE));
    assert_eq!(
        mgr.mutex_relock_after_wait(id, RecursionDepth::ONE),
        MutexAcquisition::Acquired
    );
    assert_eq!(mgr.mutex_unlock(id), MutexRelease::Released);
}

#[test]
fn mutex_recursion_depth_rejects_zero_and_overflow() {
    assert!(RecursionDepth::new(0).is_none());
    assert_eq!(RecursionDepth::ONE.get(), 1);
    assert_eq!(RecursionDepth::ONE.checked_increment().unwrap().get(), 2);
    let maximum = RecursionDepth::new(u32::MAX).expect("positive depth");
    assert!(maximum.checked_increment().is_none());
}

// -- Condition variable unit tests --------------------------------------

#[test]
fn condition_variable_create() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let mx = mgr.create_mutex(None).expect("mutex creation");
    let cv = mgr.create_condition_variable(mx, Some(LispString::from_unibyte(b"cv1".to_vec())));
    assert!(cv.is_ok());
    let cv_id = cv.unwrap();
    assert!(mgr.is_condition_variable(cv_id));
    assert_eq!(
        mgr.condition_variable_name(cv_id)
            .and_then(|s| s.as_utf8_str()),
        Some("cv1")
    );
    assert_eq!(mgr.condition_variable_mutex(cv_id), mx);
}

#[test]
fn condition_variable_requires_valid_mutex() {
    crate::test_utils::init_test_tracing();
    let mut mgr = ThreadManager::new();
    let mutex = mgr.create_mutex(None).expect("mutex creation");
    let condition = mgr
        .create_condition_variable(mutex, None)
        .expect("condition creation");
    let main = mgr.thread_handle(0).expect("main thread handle");
    // Typed construction cannot accept a raw ID. The dynamic Lisp boundary
    // must additionally reject real objects with another pseudovector tag.
    for wrong_kind in [Value::fixnum(999), main, condition.value()] {
        assert!(mgr.mutex_id_from_handle(&wrong_kind).is_none());
    }
}

// -- Builtin-level tests -----------------------------------------------

#[test]
fn test_builtin_make_thread_runs_function() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // Define a simple function that returns 42
    eval.set_variable("thread-test-result", Value::NIL);
    eval.set_function(
        "thread-test-fn",
        Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![], // empty body → nil
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        }),
    );

    let result = builtin_make_thread(
        &mut eval,
        vec![Value::symbol("thread-test-fn"), Value::string("worker")],
    );
    assert!(result.is_ok());
    let tid = result.unwrap();
    assert_eq!(tagged_object_id(&tid, ThreadingKind::Thread), Some(1));
}

#[test]
fn test_builtin_make_thread_accepts_buffer_disposition_arg() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_make_thread(
        &mut eval,
        vec![
            Value::make_lambda(neovm_value::value::LambdaData {
                params: neovm_value::value::LambdaParams::simple(vec![]),
                body: vec![],
                env: None,
                docstring: None,
                doc_form: None,
                interactive: None,
            }),
            Value::string("worker"),
            Value::symbol("silently"),
        ],
    );
    assert!(result.is_ok());
    let thread = result.unwrap();
    let thread_id = tagged_object_id(&thread, ThreadingKind::Thread).unwrap();
    assert_eq!(thread_id, 1);
    // GNU thread.c:1052-1059 reads the retained thread object, including
    // after run_thread unlinks its live registration (:853-859).
    assert!(eval.tagged_heap.owns_heap_value_for_test(thread));
    assert_eq!(
        eval.threads.thread_buffer_disposition_for_value(thread),
        Some(Value::symbol("silently"))
    );
}

#[test]
fn test_builtin_make_thread_rejects_more_than_three_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_make_thread(
        &mut eval,
        vec![
            Value::make_lambda(neovm_value::value::LambdaData {
                params: neovm_value::value::LambdaParams::simple(vec![]),
                body: vec![],
                env: None,
                docstring: None,
                doc_form: None,
                interactive: None,
            }),
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ],
    );
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-number-of-arguments"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn test_builtin_threadp() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = builtin_current_thread(&mut eval, vec![]).unwrap();

    let r = builtin_threadp(&mut eval, vec![current]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_truthy());

    let r = builtin_threadp(&mut eval, vec![Value::fixnum(0)]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());

    let r = builtin_threadp(&mut eval, vec![Value::string("nope")]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());

    let fake = Value::cons(Value::symbol("thread"), Value::fixnum(999));
    let r = builtin_threadp(&mut eval, vec![fake]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());

    let forged_main = Value::cons(Value::symbol("thread"), Value::fixnum(0));
    let r = builtin_threadp(&mut eval, vec![forged_main]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());
}

#[test]
fn test_builtin_current_thread() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_current_thread(&mut eval, vec![]);
    assert!(result.is_ok());
    assert_eq!(
        tagged_object_id(&result.unwrap(), ThreadingKind::Thread),
        Some(0)
    );
}

#[test]
fn test_builtin_current_thread_returns_stable_handle_identity() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let first = builtin_current_thread(&mut eval, vec![]).unwrap();
    let second = builtin_current_thread(&mut eval, vec![]).unwrap();
    assert!(eq_value(&first, &second));
}

#[test]
fn test_main_thread_variable_matches_current_thread() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = builtin_current_thread(&mut eval, vec![]).unwrap();
    let main_thread = eval.obarray.symbol_value_copied("main-thread").unwrap();
    assert!(eq_value(&current, &main_thread));
}

#[test]
fn test_main_thread_tracks_current_buffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let original = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    assert_eq!(eval.threads.thread_current_buffer(0), Some(original));
    let other = eval.edit.buffers.create_buffer("thread-main-other");
    eval.switch_current_buffer(other)
        .expect("switch current buffer");
    assert_eq!(eval.threads.thread_current_buffer(0), Some(other));
}

#[test]
fn test_builtin_thread_yield() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_thread_yield(&mut eval, vec![]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn test_thread_yielding_worker_can_be_signaled_and_joined() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = eval
        .eval_str(
            r#"(condition-case e
                 (let ((worker (make-thread (lambda () (while t (thread-yield))))))
                   (thread-signal worker 'quit nil)
                   (thread-join worker))
                 (quit (car e)))"#,
        )
        .expect("yielding worker signal form");
    assert_eq!(result, Value::symbol("quit"));
}

#[test]
fn worker_default_toplevel_write_cannot_mutate_callers_suspended_binding() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = eval
        .eval_str(
            r#"(let ((undo-limit 5))
                 (let ((worker
                        (make-thread
                         (lambda ()
                           (set-default-toplevel-value 'undo-limit "bad")))))
                   ;; GNU runs the worker at a release point, not during
                   ;; make-thread (src/thread.c:924-925/:757+). Join it so the
                   ;; worker actually attempts the write; pinned probe: (5 nil).
                   (thread-join worker)
                   (list undo-limit (thread-live-p worker))))"#,
        )
        .expect("worker failure remains local to the worker");
    assert_eq!(
        neovm_value::value::list_to_vec(&result),
        Some(vec![Value::fixnum(5), Value::NIL])
    );
}

#[test]
fn worker_signal_cannot_invoke_callers_handler_bind() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = eval
        .eval_str(
            r#"(progn
                 (setq vm-thread-caller-handler-fired nil)
                 (handler-bind-1
                  (lambda ()
                    (let ((worker
                           (make-thread (lambda () (signal 'error '(worker))))))
                      (thread-join worker))
                    vm-thread-caller-handler-fired)
                  '(error)
                  (lambda (_data)
                    (setq vm-thread-caller-handler-fired t))))"#,
        )
        .expect("worker signal remains local to its thread");
    assert_eq!(result, Value::NIL);
}

#[test]
fn worker_throw_cannot_target_callers_catch() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = eval
        .eval_str(
            r#"(catch 'vm-thread-caller-catch
                 (let ((worker
                        (make-thread
                         (lambda () (throw 'vm-thread-caller-catch 'worker)))))
                   (thread-join worker))
                 'caller)"#,
        )
        .expect("worker throw is recorded as the worker's uncaught throw");
    assert_eq!(result, Value::symbol("caller"));
}

#[test]
fn parked_caller_specpdl_remains_gc_rooted_while_worker_runs() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = eval
        .eval_str(
            r#"(let ((vm-thread-parked-root (list 'kept)))
                 (let ((worker (make-thread (lambda () (garbage-collect)))))
                   (thread-join worker))
                 vm-thread-parked-root)"#,
        )
        .expect("parked caller binding survives worker GC");
    assert_eq!(
        neovm_value::value::list_to_vec(&result),
        Some(vec![Value::symbol("kept")])
    );
}

#[test]
fn failed_sim_thread_entry_discards_registered_thread() {
    crate::test_utils::init_test_tracing();
    // S3 made the Green runtime the default dispatch; this row exercises the
    // deferred SIM thread entry, so the simulated world is explicit.
    let mut eval = Context::new_with_threading(
        crate::emacs_core::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let symbol = neovm_value::intern::intern("undo-limit");
    let specpdl_depth = eval.specpdl.len();
    let outer_default = super::super::data::default_value_by_id(&eval, symbol)
        .expect("undo-limit has a forwarded default");
    eval.try_specbind(symbol, Value::fixnum(5))
        .expect("bind valid undo-limit");
    let rejected = Value::string("bad");
    super::super::eval::set_default_toplevel_value(
        &mut eval,
        vec![Value::from_sym_id(symbol), rejected],
    )
    .expect("install rejected saved value");
    let before = eval.threads.all_thread_ids();

    // Sim creation returns before the worker enters its runtime. Exercise
    // the rejected restore at the deferred-entry seam, not at construction.
    let worker = builtin_make_thread(&mut eval, vec![Value::NIL])
        .expect("creation defers worker runtime entry");
    let worker_id = expect_thread_id(&eval.threads, &worker).expect("registered worker");
    assert!(eval.threads.thread_is_pending_sim_run(worker_id));
    assert!(matches!(
        run_pending_sim_thread(&mut eval, worker_id).kinded_ref(),
        Err(FlowRef::Signal(signal))
            if signal.symbol_name() == "wrong-type-argument"
                && signal.data == vec![Value::symbol("integerp"), rejected]
    ));
    assert_eq!(
        eval.threads.all_thread_ids(),
        before,
        "a thread whose deferred runtime entry failed leaves the live registry"
    );

    super::super::eval::set_default_toplevel_value(
        &mut eval,
        vec![Value::from_sym_id(symbol), outer_default],
    )
    .expect("restore valid saved value for cleanup");
    eval.unbind_to_with_result(specpdl_depth, Ok(Value::NIL))
        .expect("clean up dynamic binding");
}

#[test]
fn failed_blocked_thread_entry_preserves_continuation() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let thread_id = eval.threads.create_thread(Value::NIL, ThreadName::UNNAMED);
    eval.threads.start_thread(thread_id);
    let continuation = Value::list(vec![Value::symbol("ignore")]);
    eval.threads
        .block_thread(thread_id, Value::NIL, continuation);

    let symbol = neovm_value::intern::intern("undo-limit");
    let specpdl_depth = eval.specpdl.len();
    let outer_default = super::super::data::default_value_by_id(&eval, symbol)
        .expect("undo-limit has a forwarded default");
    eval.try_specbind(symbol, Value::fixnum(5))
        .expect("bind valid undo-limit");
    super::super::eval::set_default_toplevel_value(
        &mut eval,
        vec![Value::from_sym_id(symbol), Value::string("bad")],
    )
    .expect("install rejected saved value");

    assert!(matches!(
        resume_blocked_thread(&mut eval, thread_id).kinded_ref(),
        Err(FlowRef::Signal(_))
    ));
    let thread = eval
        .threads
        .get_thread(thread_id)
        .expect("blocked thread remains registered");
    assert_eq!(
        thread.native().phase(),
        ThreadPhase::Active(RunState::Blocked)
    );
    assert_eq!(thread.children().blocked_remaining_forms(), continuation);

    super::super::eval::set_default_toplevel_value(
        &mut eval,
        vec![Value::from_sym_id(symbol), outer_default],
    )
    .expect("restore valid saved value for cleanup");
    eval.unbind_to_with_result(specpdl_depth, Ok(Value::NIL))
        .expect("clean up dynamic binding");
}

#[test]
fn test_builtin_thread_name_main() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = builtin_current_thread(&mut eval, vec![]).unwrap();
    let result = builtin_thread_name(&mut eval, vec![current]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn test_builtin_thread_live_p_main() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = builtin_current_thread(&mut eval, vec![]).unwrap();
    let result = builtin_thread_live_p(&mut eval, vec![current]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_truthy());
}

#[test]
fn test_builtin_all_threads_includes_main() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_all_threads(&mut eval, vec![]);
    assert!(result.is_ok());
    let list = neovm_value::value::list_to_vec(&result.unwrap()).unwrap();
    assert!(!list.is_empty());
    assert!(
        list.iter()
            .any(|v| tagged_object_id(v, ThreadingKind::Thread) == Some(0))
    );
}

#[test]
fn threads_feature_and_main_thread_binding_match_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = eval
        .eval_str(
            "(list (featurep 'threads)
                   (memq 'threads features)
                   (boundp 'main-thread)
                   (threadp main-thread)
                   (fboundp 'main-thread))",
        )
        .expect("thread feature probe");

    let items = neovm_value::value::list_to_vec(&result).expect("list result");
    assert_eq!(items[0], Value::T);
    assert!(items[1].is_cons());
    assert_eq!(items[2], Value::T);
    assert_eq!(items[3], Value::T);
    assert_eq!(items[4], Value::NIL);
}

#[test]
fn test_builtin_all_threads_lists_created_worker_until_join() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let worker = builtin_make_thread(
        &mut eval,
        vec![Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![],
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        })],
    )
    .unwrap();
    let result = builtin_all_threads(&mut eval, vec![]).unwrap();
    let list = neovm_value::value::list_to_vec(&result).unwrap();
    // GNU `Fmake_thread` links the thread into `all_threads` and returns while
    // the creator still holds the global lock (src/thread.c:885-947,
    // link at :924-925); `run_thread` runs only after `acquire_global_lock`
    // (:757+). So a created worker that has not run yet is live
    // (`thread_live_p` :76/:1036-1045) and listed (`all-threads` :1146-1160).
    // Pinned GNU 31.1 probes: before any release point `(t t)` 15/15; after
    // `thread-join` (a release point) `(nil nil)` 2/2.
    assert!(list.iter().any(|value| eq_value(value, &worker)));
    assert_eq!(
        builtin_thread_live_p(&mut eval, vec![worker]).unwrap(),
        Value::T
    );
    assert!(eval.tagged_heap.owns_heap_value_for_test(worker));

    builtin_thread_join(&mut eval, vec![worker]).unwrap();
    let after_join = builtin_all_threads(&mut eval, vec![]).unwrap();
    let after_join = neovm_value::value::list_to_vec(&after_join).unwrap();
    assert!(!after_join.iter().any(|value| eq_value(value, &worker)));
    assert_eq!(
        builtin_thread_live_p(&mut eval, vec![worker]).unwrap(),
        Value::NIL
    );
}

/// GNU unlinks a thread that has run and exited even without a join: the
/// worker frees its specpdl and leaves `all_threads` at src/thread.c:790-864
/// (`:823`, unlink `:853-864`), and `all-threads` lists only live threads
/// (`:1146-1160`). Release-point probe on the pinned GNU 31.1 build: after a
/// blocking wait the created workers are gone (`live=1` 3/3); without a
/// release they stay live (`live=4` 3/3, see the sibling created-window
/// test). The simulation's release point is `thread-yield`.
#[test]
fn test_builtin_all_threads_excludes_finished_unjoined_worker() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let worker = builtin_make_thread(
        &mut eval,
        vec![Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![],
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        })],
    )
    .unwrap();
    // The created worker is live until the release point; there it runs,
    // exits and is unlinked even though nobody joined it.
    builtin_thread_yield(&mut eval, vec![]).unwrap();
    let result = builtin_all_threads(&mut eval, vec![]).unwrap();
    let list = neovm_value::value::list_to_vec(&result).unwrap();
    assert!(
        !list.iter().any(|value| eq_value(value, &worker)),
        "a worker that ran and exited is unlinked even without join"
    );
    assert_eq!(
        builtin_thread_live_p(&mut eval, vec![worker]).unwrap(),
        Value::NIL
    );
    assert!(eval.tagged_heap.owns_heap_value_for_test(worker));
}

#[test]
fn test_builtin_thread_join_finished() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // Create and run a thread
    let tid_val = builtin_make_thread(
        &mut eval,
        vec![Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![],
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        })],
    )
    .unwrap();

    // Join it
    let result = builtin_thread_join(&mut eval, vec![tid_val]);
    assert!(result.is_ok());
}

#[test]
fn test_builtin_thread_join_current_thread_errors() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = builtin_current_thread(&mut eval, vec![]).unwrap();
    let result = builtin_thread_join(&mut eval, vec![current]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data.len(), 1);
            assert_eq!(
                sig.data[0].as_utf8_str(),
                Some("Cannot join current thread")
            );
        }
        other => panic!("expected error signal for self-join, got {other:?}"),
    }
}

#[test]
fn test_builtin_thread_signal_non_current_is_noop() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let tid_val = builtin_make_thread(
        &mut eval,
        vec![Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![],
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        })],
    )
    .unwrap();

    let result = builtin_thread_signal(
        &mut eval,
        vec![tid_val, Value::symbol("test-error"), Value::string("oops")],
    );
    assert!(result.is_ok());

    // Signaling an already-finished non-current thread does not set global last-error.
    let err = builtin_thread_last_error(&mut eval, vec![]);
    assert!(err.is_ok());
    assert!(err.unwrap().is_nil());
}

/// GNU `Fthread_signal`'s main-thread branch (`src/thread.c:1002-1021`):
/// the error is NOT stored on the main thread; it becomes a `THREAD_EVENT`
/// carrying the SENDER's handle, the error symbol and the data.
///
/// The event crosses a mutator boundary as `SharedRoot`s, and its DATA stays
/// alive through a full collection after the producing Lisp value is gone.
#[test]
fn thread_signal_to_main_queues_a_thread_event() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let target = eval.threads.ids.main_thread();
    let main = builtin_current_thread(&mut eval, vec![]).unwrap();
    let worker = eval.threads.create_thread(Value::NIL, ThreadName::UNNAMED);
    eval.threads.enter_thread(worker);
    let sender = eval.threads.thread_handle(worker).expect("worker handle");

    let event = {
        let data = Value::list(vec![Value::fixnum(424242)]);
        let result = builtin_thread_signal(&mut eval, vec![main, Value::symbol("error"), data]);
        eval.threads.restore_thread(0);
        assert_eq!(result.unwrap(), Value::NIL);
        let mut events = eval.threads.take_thread_events(target).unwrap();
        assert_eq!(
            events.len(),
            1,
            "one THREAD_EVENT queued for the main thread"
        );
        assert!(
            eval.threads.take_thread_events(target).unwrap().is_empty(),
            "drained once"
        );
        events.pop().unwrap()
    };

    // `data` went out of scope; only the event's root keeps it alive.
    eval.gc_collect_exact();
    let sender_value = eval
        .materialize(&event.sender)
        .expect("same-heap sender root")
        .value();
    assert_eq!(
        sender_value.bits(),
        sender.bits(),
        "the event carries the sending thread's canonical handle"
    );
    let error_value = eval
        .materialize(&event.error_symbol)
        .expect("same-heap error-symbol root")
        .value();
    assert_eq!(error_value, Value::symbol("error"));
    let data_value = eval
        .materialize(&event.data)
        .expect("same-heap data root")
        .value();
    assert_eq!(data_value.cons_car(), Value::fixnum(424242));
    // GNU shows the message through the event; nothing is recorded as the
    // signalled thread's own error.
    let last_error = builtin_thread_last_error(&mut eval, vec![]).unwrap();
    assert!(last_error.is_nil());
}

/// `thread-signal`'s THREAD_EVENT transport is fallible by construction: on a
/// heap that is not the one installed for the current mutator it returns a
/// Lisp `(error "…")` instead of panicking.
///
/// Lisp execution cannot reach this — the signalling evaluator is by
/// construction the mutator whose heap its thread installed — so the test
/// builds the mismatch deliberately: park each Context before switching,
/// then nest the second heap while checking the first Context's transport.
#[test]
fn thread_event_sharing_reports_a_foreign_heap_as_a_lisp_error() {
    crate::test_utils::init_test_tracing();
    let first = Context::new(crate::test_utils::unit_runtime());
    let sender = Value::string("sender");
    let parked_first = first.park_for_test();
    let second = Context::new(crate::test_utils::unit_runtime());
    let second_heap = second.tagged_heap.heap_root();
    let _parked_second = second.park_for_test();
    let first = parked_first.resume_for_test().expect("resume first");
    // SAFETY: `_parked_second` owns `second_heap` and `first` owns the
    // displaced root; both outlive `_nested`.
    let _nested =
        unsafe { neovm_value::tagged::gc::NestedTaggedHeapInstall::install_bare(second_heap) };
    // SAFETY: `first` and `sender` outlive the call, and the identity check
    // fails before either value is touched.
    let result = unsafe { InFlightThreadEvent::share(&first, sender, Value::NIL, Value::NIL) };
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert!(
                sig.data[0]
                    .as_utf8_str()
                    .is_some_and(|message| message.contains("heap")),
                "the transport error names the heap invariant: {:?}",
                sig.data
            );
        }
        Ok(_) => panic!("a foreign-heap THREAD_EVENT must be a Lisp error"),
        Err(other) => panic!("expected the transport error signal, got {other:?}"),
    }
}

#[test]
fn test_builtin_thread_signal_current_thread_raises() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = builtin_current_thread(&mut eval, vec![]).unwrap();
    let result = builtin_thread_signal(
        &mut eval,
        vec![current, Value::symbol("foo"), Value::fixnum(1)],
    );
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "foo");
            assert_eq!(sig.raw_data, Some(Value::fixnum(1)));
        }
        other => panic!("expected signal from thread-signal current thread, got {other:?}"),
    }
}

#[test]
fn test_builtin_thread_signal_preserves_raw_symbol_identity_through_join() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let thread = builtin_make_thread(
        &mut eval,
        vec![Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![Value::fixnum(42)],
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        })],
    )
    .unwrap();
    let raw_symbol = neovm_value::intern::intern_lisp_string(&LispString::from_unibyte(vec![0xff]));
    let data = Value::list(vec![Value::string("oops")]);

    assert_eq!(
        builtin_thread_signal(
            &mut eval,
            vec![thread, Value::from_sym_id(raw_symbol), data],
        )
        .unwrap(),
        Value::NIL
    );

    match builtin_thread_join(&mut eval, vec![thread]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol, raw_symbol);
            assert_eq!(sig.raw_data, Some(data));
        }
        other => panic!("expected thread-join to preserve the raw signal: {other:?}"),
    }
}

/// GNU thread.c:985-991,1004-1031 stores an injected error in the actual
/// thread object even after exit; Fthread_join:1135-1143 re-raises that error.
/// A retained joined thread must not need a live native registration to signal.
fn signal_joined_terminal_thread(mode: super::super::eval::ThreadingMode) {
    let mut eval = Context::new_with_threading(mode, crate::test_utils::unit_runtime());
    let thread = eval
        .eval_str("(setq p15-signal-retained-thread (make-thread (lambda () 42)))")
        .unwrap();
    assert_eq!(
        builtin_thread_join(&mut eval, vec![thread]).unwrap(),
        Value::fixnum(42)
    );
    let native = tagged_object_id(&thread, ThreadingKind::Thread).unwrap();
    assert!(eval.threads.thread_handle(native).is_none());
    eval.gc_collect_exact();

    let raw_symbol = neovm_value::intern::intern_lisp_string(&LispString::from_unibyte(vec![0xff]));
    let data = Value::cons(Value::string("terminal signal"), Value::fixnum(17));
    assert_eq!(
        builtin_thread_signal(
            &mut eval,
            vec![thread, Value::from_sym_id(raw_symbol), data],
        )
        .unwrap(),
        Value::NIL
    );
    eval.gc_collect_exact();

    match builtin_thread_join(&mut eval, vec![thread]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol, raw_symbol);
            assert_eq!(sig.raw_data, Some(data));
        }
        other => panic!("joined terminal thread lost its injected raw signal: {other:?}"),
    }
    assert!(eval.threads.thread_handle(native).is_none());
    assert!(
        builtin_thread_live_p(&mut eval, vec![thread])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_thread_last_error(&mut eval, vec![])
            .unwrap()
            .is_nil()
    );
    eval.green_teardown();
}

#[test]
fn p15_signal_joined_terminal_thread_sim() {
    signal_joined_terminal_thread(super::super::eval::ThreadingMode::Sim);
}

#[test]
fn p15_signal_joined_terminal_thread_green() {
    signal_joined_terminal_thread(super::super::eval::ThreadingMode::Green);
}

#[test]
fn test_builtin_thread_last_error_cleanup() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.threads
        .record_last_error(Value::list(vec![Value::symbol("err"), Value::fixnum(1)]));

    let e1 = builtin_thread_last_error(&mut eval, vec![Value::NIL]).unwrap();
    assert!(e1.is_truthy());

    // Cleanup
    let e2 = builtin_thread_last_error(&mut eval, vec![Value::T]).unwrap();
    assert!(e2.is_truthy());

    // Should be gone now
    let e3 = builtin_thread_last_error(&mut eval, vec![]).unwrap();
    assert!(e3.is_nil());
}

#[test]
fn test_builtin_thread_blocker_reads_runtime_state() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let current = builtin_current_thread(&mut eval, vec![]).unwrap();
    eval.threads
        .set_thread_blocker(0, Value::symbol("vm-blocked"));
    assert_eq!(
        builtin_thread_blocker(&mut eval, vec![current]).unwrap(),
        Value::symbol("vm-blocked")
    );
    eval.threads.clear_thread_blocker(0);
    assert_eq!(
        builtin_thread_blocker(&mut eval, vec![current]).unwrap(),
        Value::NIL
    );
}

#[test]
fn test_builtin_thread_buffer_disposition_round_trips() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let worker = builtin_make_thread(
        &mut eval,
        vec![Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![],
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        })],
    )
    .unwrap();

    assert_eq!(
        builtin_thread_buffer_disposition(&mut eval, vec![worker]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        builtin_thread_set_buffer_disposition(&mut eval, vec![worker, Value::T]).unwrap(),
        Value::T
    );
    assert_eq!(
        builtin_thread_buffer_disposition(&mut eval, vec![worker]).unwrap(),
        Value::T
    );
}

#[test]
fn test_builtin_thread_set_buffer_disposition_rejects_non_nil_main_thread_value() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let main_thread = builtin_current_thread(&mut eval, vec![]).unwrap();
    match builtin_thread_set_buffer_disposition(&mut eval, vec![main_thread, Value::T]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("null"), Value::T]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn test_builtin_make_thread_preserves_caller_current_buffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let main_buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let worker_buffer = eval.edit.buffers.create_buffer("thread-worker-buffer");

    eval.set_function(
        "thread-switch-buffer",
        Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![
                Value::list(vec![
                    Value::symbol("set-buffer"),
                    Value::make_buffer(worker_buffer),
                ]),
                Value::list(vec![Value::symbol("current-buffer")]),
            ],
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        }),
    );

    let thread = builtin_make_thread(&mut eval, vec![Value::symbol("thread-switch-buffer")])
        .expect("make-thread");
    let joined = builtin_thread_join(&mut eval, vec![thread]).expect("thread-join");

    assert_eq!(joined, Value::make_buffer(worker_buffer));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(main_buffer));
    assert_eq!(
        eval.threads.thread_current_buffer_for_value(thread),
        Some(worker_buffer)
    );
    assert_eq!(eval.threads.thread_current_buffer(0), Some(main_buffer));
}

// -- Mutex builtin tests ------------------------------------------------

#[test]
fn test_builtin_make_mutex() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_make_mutex(&mut eval, vec![Value::string("my-mutex")]);
    assert!(result.is_ok());
    let mx = result.unwrap();
    assert_eq!(tagged_object_id(&mx, ThreadingKind::Mutex), Some(1));
}

#[test]
fn test_builtin_mutexp() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();

    let r = builtin_mutexp(&mut eval, vec![mx]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_truthy());

    let r = builtin_mutexp(&mut eval, vec![Value::fixnum(1)]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());

    let r = builtin_mutexp(&mut eval, vec![Value::NIL]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());

    let forged = Value::cons(Value::symbol("mutex"), Value::fixnum(1));
    let r = builtin_mutexp(&mut eval, vec![forged]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());
}

#[test]
fn test_builtin_mutex_name() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![Value::string("named-mx")]).unwrap();
    let result = builtin_mutex_name(&mut eval, vec![mx]);
    assert!(result.is_ok());
    assert_eq!(result.unwrap().as_utf8_str(), Some("named-mx"));
}

#[test]
fn test_builtin_mutex_lock_unlock() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let lock_result = builtin_mutex_lock(&mut eval, vec![mx]);
    assert!(lock_result.is_ok());
    let unlock_result = builtin_mutex_unlock(&mut eval, vec![mx]);
    assert!(unlock_result.is_ok());
}

// -- Condition variable builtin tests -----------------------------------

#[test]
fn test_builtin_make_condition_variable() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let result = builtin_make_condition_variable(&mut eval, vec![mx, Value::string("my-cv")]);
    assert!(result.is_ok());
    assert!(tagged_object_id(&result.unwrap(), ThreadingKind::CondVar).is_some());
}

#[test]
fn test_builtin_condition_variable_p() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let cv = builtin_make_condition_variable(&mut eval, vec![mx]).unwrap();

    let r = builtin_condition_variable_p(&mut eval, vec![cv]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_truthy());

    let r = builtin_condition_variable_p(&mut eval, vec![Value::fixnum(1)]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());

    let r = builtin_condition_variable_p(&mut eval, vec![Value::NIL]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());

    let forged = Value::cons(Value::symbol("condition-variable"), Value::fixnum(1));
    let r = builtin_condition_variable_p(&mut eval, vec![forged]);
    assert!(r.is_ok());
    assert!(r.unwrap().is_nil());
}

#[test]
fn test_builtin_condition_name() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let unnamed = builtin_make_condition_variable(&mut eval, vec![mx]).unwrap();
    let named =
        builtin_make_condition_variable(&mut eval, vec![mx, Value::string("cv-compat-name")])
            .unwrap();

    let unnamed_name = builtin_condition_name(&mut eval, vec![unnamed]).unwrap();
    assert!(unnamed_name.is_nil());

    let named_name = builtin_condition_name(&mut eval, vec![named]).unwrap();
    assert_eq!(named_name, Value::string("cv-compat-name"));
}

#[test]
fn thread_mutex_and_condition_names_preserve_raw_unibyte_payloads() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let raw = Value::heap_string(LispString::from_unibyte(vec![0xFF]));

    let thread = builtin_make_thread(
        &mut eval,
        vec![
            Value::make_lambda(neovm_value::value::LambdaData {
                params: neovm_value::value::LambdaParams::simple(vec![]),
                body: vec![],
                env: None,
                docstring: None,
                doc_form: None,
                interactive: None,
            }),
            raw,
        ],
    )
    .unwrap();
    let thread_name = builtin_thread_name(&mut eval, vec![thread]).unwrap();
    let thread_name = thread_name.as_lisp_string().expect("thread name");
    assert!(!thread_name.is_multibyte());
    assert_eq!(thread_name.as_bytes(), &[0xFF]);

    let mutex = builtin_make_mutex(&mut eval, vec![raw]).unwrap();
    let mutex_name = builtin_mutex_name(&mut eval, vec![mutex]).unwrap();
    let mutex_name = mutex_name.as_lisp_string().expect("mutex name");
    assert!(!mutex_name.is_multibyte());
    assert_eq!(mutex_name.as_bytes(), &[0xFF]);

    let cv = builtin_make_condition_variable(&mut eval, vec![mutex, raw]).unwrap();
    let cv_name = builtin_condition_name(&mut eval, vec![cv]).unwrap();
    let cv_name = cv_name.as_lisp_string().expect("condition name");
    assert!(!cv_name.is_multibyte());
    assert_eq!(cv_name.as_bytes(), &[0xFF]);
}

#[test]
fn test_builtin_condition_mutex() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let cv = builtin_make_condition_variable(&mut eval, vec![mx]).unwrap();
    let result = builtin_condition_mutex(&mut eval, vec![cv]).unwrap();
    assert!(eq_value(&result, &mx));
}

#[test]
fn test_builtin_condition_name_wrong_type_argument() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_condition_name(&mut eval, vec![Value::NIL]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("condition-variable-p"), Value::NIL]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn test_builtin_condition_mutex_wrong_type_argument() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_condition_mutex(&mut eval, vec![Value::fixnum(1)]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("condition-variable-p"), Value::fixnum(1)]
            );
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

/// The name is historical (the simulated backend used to make
/// `condition-wait` a no-op). GNU `condition-wait` blocks until another
/// thread notifies the condition (src/thread.c:446-501), so the wait must
/// run the notifier and return only after it fired.
#[test]
fn test_builtin_condition_wait_noop() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let cv = builtin_make_condition_variable(&mut eval, vec![mx]).unwrap();
    let owner_error = builtin_condition_wait(&mut eval, vec![cv]);
    assert!(owner_error.is_err());
    // The notifier is a created worker using globals: a worker does not see
    // the main thread's dynamic bindings (GNU Fmake_thread, thread.c:913-919).
    eval.set_variable("vm-cv-mutex", mx);
    eval.set_variable("vm-cv-condition", cv);
    eval.eval_str(
        r#"(progn
             (mutex-lock vm-cv-mutex)
             (make-thread (lambda ()
                            (mutex-lock vm-cv-mutex)
                            (condition-notify vm-cv-condition)
                            (mutex-unlock vm-cv-mutex)))
             (prog1 (condition-wait vm-cv-condition)
               (mutex-unlock vm-cv-mutex)))"#,
    )
    .expect("condition-wait runs the notifier at its release point");
    let locked_again = builtin_mutex_lock(&mut eval, vec![mx]);
    assert!(locked_again.is_ok());
    let unlock = builtin_mutex_unlock(&mut eval, vec![mx]);
    assert!(unlock.is_ok());
}

/// A worker `condition-wait` inside `with-mutex` must park. Returning at
/// once reads the flag before main sets it (GNU `Fcondition_wait` parks,
/// src/thread.c:446-501). The `unwind-protect` cleanup stays parked and
/// unlocks once, after the resume relocks.
#[test]
fn test_worker_condition_wait_inside_with_mutex_parks() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let value = eval
        .eval_str(
            r#"(eval
                 '(progn
                    (defvar e8s-park-flag nil)
                    (setq e8s-park-flag nil)
                    (let* ((m (make-mutex))
                           (c (make-condition-variable m))
                           (ready nil)
                           (th (make-thread
                                (lambda ()
                                  ;; `with-mutex` is a Lisp macro. This is its
                                  ;; expansion: the cleanup is an unwind-protect.
                                  (let ((sym m))
                                    (mutex-lock sym)
                                    (unwind-protect
                                        (progn
                                          (setq ready t)
                                          (condition-notify c t)
                                          (condition-wait c)
                                          e8s-park-flag)
                                      (mutex-unlock sym))))
                                "park-waiter")))
                      (let ((sym m))
                        (mutex-lock sym)
                        (unwind-protect
                            (while (eq ready nil) (condition-wait c))
                          (mutex-unlock sym)))
                      (setq e8s-park-flag t)
                      (let ((sym m))
                        (mutex-lock sym)
                        (unwind-protect
                            (condition-notify c t)
                          (mutex-unlock sym)))
                      (thread-join th)))
                 t)"#,
        )
        .expect("worker parks inside with-mutex until notify");
    assert!(
        value.is_truthy(),
        "waiter saw the flag main set while it was parked, got {value:?}"
    );
}

/// A `while` that blocks in `condition-wait` must run the rest of that
/// iteration and enter the `while` again. The `let` of `rounds` is a
/// lexical frame GNU keeps live across the wait (eval.c:1151). One
/// notify, then a broadcast once `go` is set, returns from the wait twice.
#[test]
fn test_worker_while_reenters_after_condition_wait() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let value = eval
        .eval_str(
            r#"(eval
                 '(progn
                    (let* ((m (make-mutex))
                           (c (make-condition-variable m))
                           (gate (make-condition-variable m))
                           (ready nil)
                           (go nil)
                           (returns 0)
                           (th (make-thread
                                (lambda ()
                                  (let ((sym m))
                                    (mutex-lock sym)
                                    (unwind-protect
                                        (progn
                                          (setq ready t)
                                          (condition-notify gate t)
                                          (let ((rounds 0))
                                            (while (and (eq go nil) (< rounds 20))
                                              (condition-wait c)
                                              (setq returns (1+ returns))
                                              (setq rounds (1+ rounds)))
                                            (list 'ok rounds)))
                                      (mutex-unlock sym))))
                                "rewait")))
                      (let ((sym m))
                        (mutex-lock sym)
                        (unwind-protect
                            (while (eq ready nil) (condition-wait gate))
                          (mutex-unlock sym)))
                      (let ((sym m))
                        (mutex-lock sym)
                        (unwind-protect
                            (condition-notify c)
                          (mutex-unlock sym)))
                      (let ((spins 0))
                        (while (eq returns 0)
                          (setq spins (1+ spins))
                          (thread-yield)
                          (if (> spins 100000) (setq returns -1))))
                      (let ((after returns))
                        (setq go t)
                        (let ((sym m))
                          (mutex-lock sym)
                          (unwind-protect
                              (condition-notify c t)
                            (mutex-unlock sym)))
                        (list after (thread-join th) returns))))
                 t)"#,
        )
        .expect("while re-enters after condition-wait");
    let printed = crate::emacs_core::print::print_value(&value);
    assert_eq!(printed, "(1 (ok 2) 2)", "got {printed}");
}

/// Many simulated workers parked in `condition-wait` must not add their
/// `lisp-eval-depth` together. GNU stores the counter in the thread state
/// (`src/thread.h` `m_lisp_eval_depth`), so a switch of `current_thread`
/// switches the counter and a new worker starts at 0. Nesting every parked
/// waiter on one counter trips `max-lisp-eval-depth` (the cache floor is
/// 100) before the readiness notify, and main then reports the readiness
/// condvar. This is `soak_many_gated.el` at N=300 with the default limit
/// of 1600.
#[test]
fn test_sim_gated_workers_keep_separate_lisp_eval_depth() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let value = eval
        .eval_str(
            r#"(eval
                 '(progn
                    (setq max-lisp-eval-depth 100)
                    (let* ((n 24)
                           (m (make-mutex))
                           (c (make-condition-variable m))
                           (rm (make-mutex))
                           (rc (make-condition-variable rm))
                           (ready 0)
                           (go nil)
                           (ths nil)
                           (i 0))
                      (while (< i n)
                        (let ((id i))
                          (setq ths
                                (cons
                                 (make-thread
                                  (lambda ()
                                    (let ((sym m))
                                      (mutex-lock sym)
                                      (unwind-protect
                                          (progn
                                            (let ((rs rm))
                                              (mutex-lock rs)
                                              (unwind-protect
                                                  (progn
                                                    (setq ready (1+ ready))
                                                    (condition-notify rc t))
                                                (mutex-unlock rs)))
                                            (let ((rounds 0))
                                              (while (and (eq go nil) (< rounds 5))
                                                (setq rounds (1+ rounds))
                                                (condition-wait c))))
                                        (mutex-unlock sym)))
                                    (+ id 1))
                                  "mg")
                                 ths)))
                        (setq i (1+ i)))
                      (let ((sym rm))
                        (mutex-lock sym)
                        (unwind-protect
                            (let ((rounds 0))
                              (while (and (< ready n) (< rounds 50))
                                (setq rounds (1+ rounds))
                                (condition-wait rc)))
                          (mutex-unlock sym)))
                      (let ((sym m))
                        (mutex-lock sym)
                        (unwind-protect
                            (progn
                              (setq go t)
                              (condition-notify c t))
                          (mutex-unlock sym)))
                      (let ((sum 0))
                        (while ths
                          (setq sum (+ sum (thread-join (car ths))))
                          (setq ths (cdr ths)))
                        (list ready sum))))
                 t)"#,
        )
        .expect("gated workers park without sharing lisp-eval-depth");
    let printed = crate::emacs_core::print::print_value(&value);
    assert_eq!(printed, "(24 300)", "got {printed}");
}

#[test]
fn test_builtin_condition_notify_noop() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let cv = builtin_make_condition_variable(&mut eval, vec![mx]).unwrap();
    let owner_error = builtin_condition_notify(&mut eval, vec![cv]);
    assert!(owner_error.is_err());
    let lock = builtin_mutex_lock(&mut eval, vec![mx]);
    assert!(lock.is_ok());
    let result = builtin_condition_notify(&mut eval, vec![cv]);
    assert!(result.is_ok());
    let unlock = builtin_mutex_unlock(&mut eval, vec![mx]);
    assert!(unlock.is_ok());
}

// -- with-mutex special form tests --------------------------------------

#[test]
fn test_sf_with_mutex_executes_body() {
    crate::test_utils::init_test_tracing();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let mx_id = eval.threads.mutex_id_from_handle(&mx).unwrap();

    // Store the mutex id in a variable so the special form can look it up
    eval.set_variable("test-mx", mx);

    // (with-mutex test-mx 42)
    let tail = vec![Value::symbol("test-mx"), Value::fixnum(42)];
    let result = sf_with_mutex(&mut eval, &tail);
    assert!(result.is_ok());
    assert_eq!(result.unwrap().as_int(), Some(42));

    // Mutex should be unlocked after with-mutex completes
    assert!(eval.threads.mutex_free(mx_id));
    assert!(!eval.threads.mutex_owned_by_current_thread(mx_id));
}

#[test]
fn test_sf_with_mutex_unlocks_on_error() {
    crate::test_utils::init_test_tracing();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let mx = builtin_make_mutex(&mut eval, vec![]).unwrap();
    let mx_id = eval.threads.mutex_id_from_handle(&mx).unwrap();
    eval.set_variable("test-mx2", mx);

    // (with-mutex test-mx2 (/ 1 0))  -- will signal arith-error
    let tail = vec![
        Value::symbol("test-mx2"),
        Value::list(vec![Value::symbol("/"), Value::fixnum(1), Value::fixnum(0)]),
    ];
    let result = sf_with_mutex(&mut eval, &tail);
    // Should propagate the error
    assert!(result.is_err());

    // But the mutex should still be unlocked
    assert!(eval.threads.mutex_free(mx_id));
    assert!(!eval.threads.mutex_owned_by_current_thread(mx_id));
}

#[test]
fn test_sf_with_mutex_wrong_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // No arguments at all
    let result = sf_with_mutex(&mut eval, &[]);
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-number-of-arguments");
            assert_eq!(
                sig.data,
                vec![
                    Value::cons(Value::fixnum(1), Value::fixnum(1)),
                    Value::fixnum(0)
                ]
            );
        }
        other => panic!("expected wrong-number-of-arguments signal, got {other:?}"),
    }
}

// -- Arity / type error tests -------------------------------------------

#[test]
fn test_thread_yield_wrong_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_thread_yield(&mut eval, vec![Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn test_current_thread_wrong_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_current_thread(&mut eval, vec![Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn test_make_thread_non_callable_returns_thread_object() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_make_thread(&mut eval, vec![Value::fixnum(42)]).unwrap();
    let is_thread = builtin_threadp(&mut eval, vec![result]).unwrap();
    assert!(is_thread.is_truthy());
}

#[test]
fn test_make_thread_non_callable_last_error_shape() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let thread = builtin_make_thread(&mut eval, vec![Value::fixnum(1)]).unwrap();
    let result = builtin_thread_join(&mut eval, vec![thread]);
    // GNU `thread-join` does not re-raise an error signalled inside the thread
    // function; it returns the thread's result. The error remains observable
    // through `thread-last-error`.
    assert!(result.is_ok());
    let err = builtin_thread_last_error(&mut eval, vec![]).unwrap();
    assert_eq!(
        super::super::print::print_value(&err),
        "(invalid-function 1)"
    );
}

#[test]
fn test_thread_last_error_is_published_when_signaled_thread_exits() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _ = builtin_thread_last_error(&mut eval, vec![Value::T]).unwrap();

    let thread = builtin_make_thread(&mut eval, vec![Value::symbol("car")]).unwrap();
    let pending_error = builtin_thread_last_error(&mut eval, vec![]).unwrap();
    assert!(pending_error.is_nil());

    // GNU records the error when the worker runs, after acquiring the global
    // lock. Joining supplies the release point and waits for that publication.
    // Internal errors are not re-raised by join, which returns the result.
    let join_result = builtin_thread_join(&mut eval, vec![thread]);
    assert_eq!(join_result.unwrap(), Value::NIL);

    let published = builtin_thread_last_error(&mut eval, vec![]).unwrap();
    assert_eq!(
        super::super::print::print_value(&published),
        "(wrong-number-of-arguments #<subr car> 0)"
    );

    let _ = builtin_thread_last_error(&mut eval, vec![Value::T]).unwrap();
    let cleared = builtin_thread_last_error(&mut eval, vec![]).unwrap();
    assert!(cleared.is_nil());
}

#[test]
fn test_thread_signal_noncurrent_thread_changes_join_outcome_without_publishing_last_error() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _ = builtin_thread_last_error(&mut eval, vec![Value::T]).unwrap();
    let thread = builtin_make_thread(
        &mut eval,
        vec![Value::make_lambda(neovm_value::value::LambdaData {
            params: neovm_value::value::LambdaParams::simple(vec![]),
            body: vec![Value::fixnum(42)],
            env: None,
            docstring: None,
            doc_form: None,
            interactive: None,
        })],
    )
    .unwrap();

    assert_eq!(
        builtin_thread_signal(
            &mut eval,
            vec![
                thread,
                Value::symbol("error"),
                Value::list(vec![Value::string("oops")])
            ],
        )
        .unwrap(),
        Value::NIL
    );

    let join_result = builtin_thread_join(&mut eval, vec![thread]);
    match join_result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data, vec![Value::string("oops")]);
        }
        other => panic!("expected thread-join to re-signal stored thread error, got {other:?}"),
    }

    let last_error = builtin_thread_last_error(&mut eval, vec![]).unwrap();
    assert!(last_error.is_nil());
}

/// GNU stores the NAME object at `make-thread` (`src/thread.c:902-909`) and
/// `Fthread_name` returns that object (`src/thread.c:941-953`), so Lisp `eq`
/// survives the round trip.
#[test]
fn thread_name_returns_the_stored_object_identity() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let name = Value::string("identity-name");
    let thread = builtin_make_thread(
        &mut eval,
        vec![
            Value::make_lambda(neovm_value::value::LambdaData {
                params: neovm_value::value::LambdaParams::simple(vec![]),
                body: vec![],
                env: None,
                docstring: None,
                doc_form: None,
                interactive: None,
            }),
            name,
        ],
    )
    .unwrap();

    let stored = builtin_thread_name(&mut eval, vec![thread]).unwrap();
    assert_eq!(
        stored.bits(),
        name.bits(),
        "thread-name must return the exact object make-thread stored"
    );
}

/// GNU `make-thread`'s `if (!NILP (name)) CHECK_STRING (name)`.
#[test]
fn make_thread_rejects_a_non_string_name() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_make_thread(
        &mut eval,
        vec![
            Value::make_lambda(neovm_value::value::LambdaData {
                params: neovm_value::value::LambdaParams::simple(vec![]),
                body: vec![],
                env: None,
                docstring: None,
                doc_form: None,
                interactive: None,
            }),
            Value::fixnum(7),
        ],
    );
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("stringp"));
            assert_eq!(sig.data[1], Value::fixnum(7));
        }
        other => panic!("expected wrong-type-argument for a fixnum NAME, got {other:?}"),
    }
}

#[test]
fn test_thread_name_nonexistent() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let fake = Value::cons(Value::symbol("thread"), Value::fixnum(999));
    let result = builtin_thread_name(&mut eval, vec![fake]);
    assert!(result.is_err());
}

#[test]
fn test_mutex_lock_nonexistent() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let fake = Value::cons(Value::symbol("mutex"), Value::fixnum(999));
    let result = builtin_mutex_lock(&mut eval, vec![fake]);
    assert!(result.is_err());
}

#[test]
fn test_condition_wait_nonexistent() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let fake = Value::cons(Value::symbol("condition-variable"), Value::fixnum(999));
    let result = builtin_condition_wait(&mut eval, vec![fake]);
    assert!(result.is_err());
}

/// A thread, a mutex and a condition variable are OPAQUE objects, not conses.
///
/// GNU gives each its own `PVEC_` tag -- `PVEC_THREAD`, `PVEC_MUTEX`,
/// `PVEC_CONDVAR` (`src/lisp.h`) -- so `consp`, `listp`, `car` and `cdr` all
/// refuse them and `type-of` names them.  neomacs represented all three as a
/// tagged cons `(thread . ID)`, which `threadp` then recognised by IDENTITY
/// against a canonical handle.  That made the PREDICATE right and left the
/// OBJECT wrong: the internals were readable with `car`, the shape leaked
/// through `consp`/`listp`, and `type-of` answered `cons`.
///
/// Measured on GNU Emacs 31.0.50, `emacs -Q --batch`, against the neomacs
/// binary before this fix -- eleven divergences over the three types:
///
///     (consp (current-thread))        GNU nil    neomacs t
///     (listp (current-thread))        GNU nil    neomacs t
///     (car (current-thread))          GNU error  neomacs thread
///     (cdr (current-thread))          GNU error  neomacs 0
///     (type-of (current-thread))      GNU thread neomacs cons
///     ... and the same for `make-mutex' and `make-condition-variable'.
///
/// It is the same shape as the fixnum-as-window-designator confusion: an
/// identity that is really opaque, spelled as a value Lisp can take apart.
#[test]
fn threads_mutexes_and_condition_variables_are_opaque_objects_not_conses() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let results = eval.eval_str_each(
        "(let ((th (current-thread))
               (mx (make-mutex \"m\"))
               (cv (make-condition-variable (make-mutex \"m2\") \"c\")))
           (prin1-to-string
            (list (consp th) (listp th) (type-of th)
                  (consp mx) (listp mx) (type-of mx)
                  (consp cv) (listp cv) (type-of cv)
                  (condition-case e (car th) (error (car e)))
                  (condition-case e (cdr th) (error (car e))))))",
    );
    let value = results
        .into_iter()
        .next()
        .expect("one form")
        .expect("the form evaluates");
    assert_eq!(
        value
            .as_str_owned()
            .expect("prin1-to-string returns a string"),
        "(nil nil thread nil nil mutex nil nil condition-variable wrong-type-argument wrong-type-argument)"
    );
}

#[cfg(test)]
#[path = "numeric_boundaries.rs"]
mod numeric_boundaries;

// GNU creation does not itself switch; Sim's eager worker must leave absent
// local entries available for the caller's later make-local-variable/rewind.
#[test]
fn sim_thread_creation_preserves_exchanged_locals_until_remake() {
    crate::test_utils::init_test_tracing();
    for (form, expected) in [
        (
            r##"(progn
  (defvar g3e-local 'default)
  (fset 'g3e-local-probe
        (lambda ()
          (let ((g3e-local 'bound))
            (list g3e-local
                  (backtrace-eval
                   '(list g3e-local (progn (kill-local-variable 'g3e-local) (setq g3e-late-worker (make-thread (lambda () nil))) g3e-local) (progn (make-local-variable 'g3e-local) (setq g3e-local 'remade) g3e-local))
                   0 'g3e-local-probe)
                  g3e-local))))
  (progn
    (set-buffer (get-buffer-create "g3e-sim-local"))
    (set (make-local-variable 'g3e-local) 'local)
    (prog1 (list (g3e-local-probe) g3e-local (local-variable-p 'g3e-local)) (thread-join g3e-late-worker))))"##,
            r##"((bound (local default remade) bound) remade t)"##,
        ),
        (
            r##"(progn
  (defvar g3e-local 'default)
  (fset 'g3e-local-probe
        (lambda ()
          (let ((g3e-local 'bound))
            (list g3e-local
                  (backtrace-eval
                   '(let ((g3e-local 'exchange-bound)) (list g3e-local (progn (kill-local-variable 'g3e-local) (setq g3e-late-worker (make-thread (lambda () nil))) g3e-local) (progn (make-local-variable 'g3e-local) (setq g3e-local 'remade) g3e-local)))
                   0 'g3e-local-probe)
                  g3e-local))))
  (progn
    (set-buffer (get-buffer-create "g3e-sim-local"))
    (set (make-local-variable 'g3e-local) 'local)
    (prog1 (list (g3e-local-probe) g3e-local (local-variable-p 'g3e-local)) (thread-join g3e-late-worker))))"##,
            r##"((bound (exchange-bound default remade) bound) local t)"##,
        ),
    ] {
        let mut eval = Context::new_with_threading(
            super::super::eval::ThreadingMode::Sim,
            crate::test_utils::unit_runtime(),
        );
        let result = eval
            .eval_str(form)
            .expect("caller remakes its local after creation");
        assert_eq!(crate::emacs_core::print::print_value(&result), expected);
    }
}

#[test]
fn sim_thread_creation_roots_the_preserved_local_values() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let result = eval.eval_str(r##"(progn
  (defvar g3e-local 'default)
  (fset 'g3e-local-probe
        (lambda ()
          (let ((g3e-local (list 'bound)))
            (list g3e-local
                  (backtrace-eval
                   '(let ((g3e-local 'exchange-bound)) (list g3e-local (progn (kill-local-variable 'g3e-local) (setq g3e-late-worker (make-thread (lambda () (garbage-collect) nil))) g3e-local) (progn (make-local-variable 'g3e-local) (setq g3e-local 'remade) g3e-local)))
                   0 'g3e-local-probe)
                  g3e-local))))
  (progn
    (set-buffer (get-buffer-create "g3e-sim-gc-local"))
    (set (make-local-variable 'g3e-local) (list 'local))
    (prog1 (list (g3e-local-probe) g3e-local (local-variable-p 'g3e-local)) (thread-join g3e-late-worker))))"##).expect("saved cons values survive worker collection");
    assert_eq!(
        crate::emacs_core::print::print_value(&result),
        "(((bound) (exchange-bound default remade) (bound)) (local) t)"
    );
}

#[test]
fn failed_sim_thread_entry_preserves_an_absent_local_entry() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let depth = eval.specpdl.len();
    let forwarded = neovm_value::intern::intern("undo-limit");
    let outer_default = super::super::data::default_value_by_id(&eval, forwarded)
        .expect("undo-limit has a forwarded default");
    eval.try_specbind(forwarded, Value::fixnum(5))
        .expect("valid binding");
    let rejected = Value::string("rejected");
    super::super::eval::set_default_toplevel_value(
        &mut eval,
        vec![Value::from_sym_id(forwarded), rejected],
    )
    .expect("save a rejected forwarded restore");
    let local_depth = eval.specpdl.len();
    eval.eval_str("(progn (defvar sim-creation-local 'default) (set (make-local-variable 'sim-creation-local) (list 'kept)))")
        .expect("make a local with a heap value");
    eval.try_specbind(
        neovm_value::intern::intern("sim-creation-local"),
        Value::symbol("bound"),
    )
    .expect("local binding lies above the forwarded binding");
    eval.eval_str("(kill-local-variable 'sim-creation-local)")
        .expect("remove local");
    let before = eval.threads.all_thread_ids();
    // Sim creation returns before the worker enters its runtime. Exercise
    // the rejected restore at the deferred-entry seam, not at construction.
    let worker = builtin_make_thread(&mut eval, vec![Value::NIL])
        .expect("creation defers worker runtime entry");
    let worker_id = expect_thread_id(&eval.threads, &worker).expect("registered worker");
    assert!(eval.threads.thread_is_pending_sim_run(worker_id));
    assert!(matches!(
        run_pending_sim_thread(&mut eval, worker_id).kinded_ref(),
        Err(FlowRef::Signal(signal))
            if signal.symbol_name() == "wrong-type-argument"
                && signal.data == vec![Value::symbol("integerp"), rejected]
    ));
    assert_eq!(eval.threads.all_thread_ids(), before);
    eval.eval_str("(set (make-local-variable 'sim-creation-local) 'replacement)")
        .expect("remake local");
    eval.unbind_to_with_result(local_depth, Ok(Value::NIL))
        .expect("restore saved local");
    let restored = eval
        .eval_str("sim-creation-local")
        .expect("local remains bound");
    assert_eq!(crate::emacs_core::print::print_value(&restored), "(kept)");
    super::super::eval::set_default_toplevel_value(
        &mut eval,
        vec![Value::from_sym_id(forwarded), outer_default],
    )
    .expect("repair forwarded saved value");
    eval.unbind_to_with_result(depth, Ok(Value::NIL))
        .expect("clean up forwarded binding");
}

/// SOAK-FINDING-2 (P11 soak): a finished thread must leave the live registry.
///
/// GNU Emacs unlinks a finished thread from `all_threads` (src/thread.c:853-859,
/// `run_thread`) and `all-threads` lists only `thread_live_p` entries
/// (thread.c:1153-1160); a finished, unreachable thread is then collected like
/// any pseudovector. Neomacs' `ThreadManager` keeps every created thread in
/// `threads`/`thread_handles` and `trace_roots` roots every handle strongly,
/// so a make-thread/thread-join loop grows without bound and no collection can
/// reclaim it; the P11 soak rows see it as long-window RSS growth that a
/// forced full collection does not stop. Red on main today; the fix belongs to
/// the thread-object owner (P15).
#[test]
fn finished_threads_are_removed_from_the_registry() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let cycle = "(progn (thread-join (make-thread (lambda () nil))) nil)";
    for _ in 0..20 {
        eval.eval_str(cycle)
            .expect("warmup make-thread/thread-join");
    }
    eval.gc_collect_exact();
    let before = eval.threads.threads.len();
    for _ in 0..200 {
        eval.eval_str(cycle).expect("make-thread/thread-join");
    }
    eval.gc_collect_exact();
    let after = eval.threads.threads.len();
    eprintln!("P15_RETAINED live_registry before={before} after={after} cycles=200");
    assert!(
        after <= before + 4,
        "finished threads accumulate in the live registry: {before} -> {after} after 200 \
         make-thread/thread-join cycles; GNU unlinks a finished thread from all_threads \
         (src/thread.c:853-859) and collects it once unreachable (thread_live_p, \
         src/thread.c:1153-1160)"
    );
}

/// GNU unlinks finished threads at src/thread.c:853-859 and sweeps
/// unreachable pseudovectors at src/alloc.c:3125-3132,3270-3285. Registry
/// retirement alone is insufficient: the heap-visible objects must die too.
#[test]
fn p15_gc_finished_thread_objects_are_reclaimed() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let cycle = "(progn (thread-join (make-thread (lambda () nil))) nil)";
    for _ in 0..20 {
        eval.eval_str(cycle)
            .expect("warmup make-thread/thread-join");
    }
    eval.gc_collect_exact();
    let before = threading_object_count(&mut eval, ThreadingKind::Thread);
    for _ in 0..200 {
        eval.eval_str(cycle).expect("make-thread/thread-join");
    }
    eval.gc_collect_exact();
    let after = threading_object_count(&mut eval, ThreadingKind::Thread);
    eprintln!(
        "P15_RETAINED thread_objects before={} after={} cycles=200",
        before.0, after.0
    );
    assert_eq!(
        after, before,
        "finished unreachable thread objects remain after full GC"
    );
}

/// Exact object telemetry, not allocator RSS or the manager's own registry.
/// This is the same boxed census exposed by `neomacs--heap-layout-stats`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThreadingObjectCount(usize);

fn threading_object_count(eval: &mut Context, kind: ThreadingKind) -> ThreadingObjectCount {
    // Post-GC accounting may allocate; the telemetry API requires closed regions.
    eval.tagged_heap.close_alloc_regions();
    let class = match kind {
        ThreadingKind::Thread => "thread",
        ThreadingKind::Mutex => "mutex",
        ThreadingKind::CondVar => "condvar",
    };
    let count = eval
        .tagged_heap
        .layout_stats()
        .boxed
        .into_iter()
        .find(|entry| entry.class == class)
        .map_or(0, |entry| entry.objects);
    ThreadingObjectCount(count)
}

/// GNU mutexes are ordinary collectible pseudovectors: src/thread.c:319-322,
/// src/alloc.c:3127-3129,3270-3285; src/thread.c:410-413 destroys dead payloads.
/// The existing P11 soak reuses mutexes, so it cannot detect this leak.
#[test]
fn p15_gc_dropped_mutex_objects_are_reclaimed() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    eval.gc_collect_exact();
    let before = threading_object_count(&mut eval, ThreadingKind::Mutex);
    for _ in 0..64 {
        eval.eval_str("(progn (make-mutex) nil)")
            .expect("allocate and drop a fresh mutex");
    }
    eval.gc_collect_exact();
    let after = threading_object_count(&mut eval, ThreadingKind::Mutex);
    eprintln!(
        "P15_RETAINED mutex_objects before={} after={} cycles=64",
        before.0, after.0
    );
    assert_eq!(after, before, "dropped mutexes survive a forced full GC");
}

/// GNU condvars retain their mutex (src/thread.h:293-297), but neither is a
/// permanent registry root: src/thread.c:434-438,592-595 and
/// src/alloc.c:3127-3132,3270-3285. No thread is created in this churn row.
#[test]
fn p15_gc_dropped_condvar_and_mutex_objects_are_reclaimed() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    eval.gc_collect_exact();
    let before = (
        threading_object_count(&mut eval, ThreadingKind::CondVar),
        threading_object_count(&mut eval, ThreadingKind::Mutex),
    );
    for _ in 0..64 {
        eval.eval_str("(progn (make-condition-variable (make-mutex)) nil)")
            .expect("allocate and drop a fresh condvar/mutex pair");
    }
    eval.gc_collect_exact();
    let after = (
        threading_object_count(&mut eval, ThreadingKind::CondVar),
        threading_object_count(&mut eval, ThreadingKind::Mutex),
    );
    eprintln!(
        "P15_RETAINED condvar_mutex_pairs before={:?} after={:?} cycles=64",
        before, after
    );
    assert_eq!(after, before, "dropped condvar/mutex pairs survive full GC");
}

/// GNU's ordinary thread pseudovector retains its name/result after unlinking
/// from all_threads (src/thread.c:853-859; src/thread.h:75-86). A reachable
/// finished object must not depend on a permanent native registry entry.
#[test]
fn p15_gc_reachable_finished_thread_preserves_name_and_result() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let result = eval.eval_str(
        "(progn (setq p15-retained-thread (make-thread (lambda () (vector 17 23)) (copy-sequence \"retained\"))) (thread-join p15-retained-thread))",
    ).expect("join a retained thread");
    let thread = eval.eval_str("p15-retained-thread").unwrap();
    let name = builtin_thread_name(&mut eval, vec![thread]).unwrap();
    let native = tagged_object_id(&thread, ThreadingKind::Thread).unwrap();
    assert!(eval.threads.thread_handle(native).is_none());

    for _ in 0..2 {
        eval.gc_collect_exact();
        for object in [thread, name, result] {
            assert!(eval.tagged_heap.owns_heap_value_for_test(object));
        }
        assert_eq!(
            builtin_thread_name(&mut eval, vec![thread]).unwrap().bits(),
            name.bits()
        );
        assert_eq!(
            builtin_thread_join(&mut eval, vec![thread]).unwrap().bits(),
            result.bits()
        );
        assert!(
            builtin_thread_live_p(&mut eval, vec![thread])
                .unwrap()
                .is_nil()
        );
        assert!(
            builtin_threadp(&mut eval, vec![thread])
                .unwrap()
                .is_truthy()
        );
    }
    eval.eval_str("(setq p15-retained-thread nil)").unwrap();
    eval.gc_collect_exact();
    assert!(!eval.tagged_heap.owns_heap_value_for_test(thread));
    assert!(!eval.tagged_heap.owns_heap_value_for_test(name));
    assert!(!eval.tagged_heap.owns_heap_value_for_test(result));
}

/// GNU condition variables retain their mutex through a Lisp-object field
/// (src/thread.h:293-297), even when no separate mutex variable remains.
#[test]
fn p15_gc_condition_variable_is_the_only_mutex_edge() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let condition = eval
        .eval_str("(setq p15-retained-condition (make-condition-variable (make-mutex)))")
        .expect("retain only the condition variable");
    let mutex = builtin_condition_mutex(&mut eval, vec![condition]).unwrap();
    for _ in 0..2 {
        eval.gc_collect_exact();
        assert!(eval.tagged_heap.owns_heap_value_for_test(condition));
        assert!(eval.tagged_heap.owns_heap_value_for_test(mutex));
        assert_eq!(
            builtin_condition_mutex(&mut eval, vec![condition])
                .unwrap()
                .bits(),
            mutex.bits()
        );
    }
    eval.eval_str("(setq p15-retained-condition nil)").unwrap();
    eval.gc_collect_exact();
    assert!(!eval.tagged_heap.owns_heap_value_for_test(condition));
    assert!(!eval.tagged_heap.owns_heap_value_for_test(mutex));
}

/// These are seven distinct sole edges, so omitting one field cannot be hidden
/// by another payload field or an evaluator temporary. GNU's native thread
/// fields are traced pseudovector words (src/thread.h:75-94); the suspended
/// continuation is Neo's equivalent of GNU's retained execution stack.
#[test]
fn p15_gc_thread_payload_fields_have_only_object_edges() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    eval.gc_stress = false;
    eval.gc_collect_exact();
    eval.tagged_heap.set_gc_threshold(usize::MAX);
    let (native, thread, probes) = eval.with_gc_inhibited(|eval| {
        let native = eval.threads.create_thread(Value::NIL, ThreadName::UNNAMED);
        let thread = eval.threads.thread_handle(native).unwrap();
        let probes: [Value; 7] =
            std::array::from_fn(|index| Value::vector(vec![Value::fixnum(index as i64)]));
        let update = |heap: &mut neovm_value::tagged::gc::TaggedHeap| {
            // SAFETY: the live registration roots this same-World ThreadObj.
            // The test retains exclusive World authority; this closure only
            // copies prepared words, without allocating, collecting or yielding.
            unsafe {
                heap.with_thread_payload_mut(thread, |payload| {
                    // `function` has a reader and no setter. Rebuild through
                    // the public constructor so the untouched words stay put.
                    let name = payload.name();
                    let error_symbol = payload.error_symbol();
                    let stored_events = payload.stored_events().to_vec();
                    *payload = neovm_value::heap_types::threading::ThreadChildren::new(
                        name,
                        probes[0],
                        probes[1],
                        Some(probes[2]),
                        probes[3],
                        probes[4],
                        error_symbol,
                        probes[6],
                        probes[5],
                        stored_events,
                    );
                })
            }
            .expect("same-World thread payload")
        };
        unsafe { neovm_value::tagged::gc::with_tagged_heap(update) };
        (native, thread, probes)
    });
    let check = |eval: &Context| {
        assert!(eval.tagged_heap.owns_heap_value_for_test(thread));
        for probe in probes {
            assert!(
                eval.tagged_heap.owns_heap_value_for_test(probe),
                "a thread-only payload vector was reclaimed"
            );
        }
        // Check membership for every vector before decoding any payload.
        for (index, probe) in probes.into_iter().enumerate() {
            assert_eq!(
                probe.as_vector_data().unwrap(),
                &[Value::fixnum(index as i64)]
            );
        }
    };
    let completed = eval.gc_count;
    if eval.tagged_heap.tagged_heap_generational_enabled() {
        assert!(eval.tagged_heap.should_run_minor(false, false));
        eval.gc_pending = true;
        eval.gc_safe_point_exact();
        assert!(eval.tagged_heap.sweep_in_progress(), "expected minor sweep");
        assert!(!eval.tagged_heap.concurrent_mark_running());
        for _ in 0..10_000 {
            if !eval.tagged_heap.sweep_in_progress() {
                break;
            }
            // A safe point paces sweep slices by allocation; drive them.
            eval.gc_collect_from_current_roots();
        }
        assert!(!eval.tagged_heap.sweep_in_progress());
        assert!(!eval.tagged_heap.mark_in_progress());
    } else {
        eval.gc_collect_exact();
    }
    assert_eq!(eval.gc_count, completed + 1);
    check(&eval);
    eval.gc_collect_exact();
    check(&eval);
    eval.threads.discard_unstarted_thread(native);
    eval.gc_collect_exact();
    assert!(!eval.tagged_heap.owns_heap_value_for_test(thread));
    for probe in probes {
        assert!(
            !eval.tagged_heap.owns_heap_value_for_test(probe),
            "a discarded thread payload stayed rooted"
        );
    }
}

/// Insert the sole young edge only after the thread owner has survived a full
/// collection. A birth-only tracer cannot satisfy this old-to-young case:
/// ordinary old roots are black during a minor, so the mutation barrier must
/// remember the thread owner. GEN0 exercises the same payload through full GC.
#[test]
fn p15_gc_old_thread_payload_remembers_young_children() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    eval.gc_stress = false;
    eval.gc_collect_exact();
    eval.tagged_heap.set_gc_threshold(usize::MAX);
    let (native, thread) = eval.with_gc_inhibited(|eval| {
        let native = eval.threads.create_thread(Value::NIL, ThreadName::UNNAMED);
        (native, eval.threads.thread_handle(native).unwrap())
    });
    eval.gc_collect_exact();
    assert!(eval.tagged_heap.owns_heap_value_for_test(thread));
    if eval.tagged_heap.tagged_heap_generational_enabled() {
        assert!(eval.tagged_heap.value_is_old_for_test(thread));
    }

    let child = eval.with_gc_inhibited(|_eval| {
        let child = Value::vector(vec![Value::fixnum(1515)]);
        let update = |heap: &mut neovm_value::tagged::gc::TaggedHeap| {
            assert!(heap.owns_heap_value_for_test(child));
            assert!(!heap.value_is_old_for_test(child));
            // SAFETY: this ordinary World Context owns the installed heap,
            // and its live registration roots the already-promoted ThreadObj.
            // The prepared child is copied before any further collection;
            // the barrier closure does not allocate, collect, or yield.
            unsafe {
                heap.with_thread_payload_mut(thread, |payload| {
                    *payload.result_mut() = child;
                })
            }
            .expect("same-World old thread payload");
        };
        unsafe { neovm_value::tagged::gc::with_tagged_heap(update) };
        child
    });
    let check = |eval: &Context| {
        assert!(eval.tagged_heap.owns_heap_value_for_test(thread));
        assert!(
            eval.tagged_heap.owns_heap_value_for_test(child),
            "the sole young child of an old thread was reclaimed"
        );
        // Membership precedes both the payload projection and vector decoding.
        assert_eq!(eval.threads.thread_result(native).bits(), child.bits());
        assert_eq!(child.as_vector_data().unwrap(), &[Value::fixnum(1515)]);
    };

    let completed = eval.gc_count;
    if eval.tagged_heap.tagged_heap_generational_enabled() {
        assert!(eval.tagged_heap.should_run_minor(false, false));
        eval.gc_pending = true;
        eval.gc_safe_point_exact();
        assert!(eval.tagged_heap.sweep_in_progress(), "expected minor sweep");
        assert!(!eval.tagged_heap.concurrent_mark_running());
        // Only one young vector was added after the full collection. One
        // ordinary continuation slice must sweep this bounded fixture fully;
        // do not replace the minor with an explicit full collection.
        eval.gc_safe_point_exact();
        assert!(!eval.tagged_heap.sweep_in_progress());
        assert!(!eval.tagged_heap.mark_in_progress());
    } else {
        eval.gc_collect_exact();
    }
    assert_eq!(eval.gc_count, completed + 1);
    check(&eval);
    if eval.tagged_heap.tagged_heap_generational_enabled() {
        assert!(eval.tagged_heap.value_is_old_for_test(child));
    }
    eval.gc_collect_exact();
    check(&eval);

    eval.threads.discard_unstarted_thread(native);
    eval.gc_collect_exact();
    assert!(!eval.tagged_heap.owns_heap_value_for_test(thread));
    assert!(!eval.tagged_heap.owns_heap_value_for_test(child));
}

#[cfg(not(feature = "gc-memory-telemetry"))]
#[path = "threading_payload_tests.rs"]
mod threading_payload_tests;

/// GNU run_thread's late unlink is independent of join (thread.c:853-859).
/// Exact heap telemetry and native roots must both return to main-only; this
/// test never joins an otherwise unreachable worker.
fn p15_external_root_words(context: &Context) -> Vec<Value> {
    let mut roots = Vec::new();
    neovm_value::tagged::transport::collect_shared_root_gc_roots(&context.tagged_heap, &mut roots);
    roots.sort_unstable_by_key(|value| value.bits());
    roots
}

#[test]
fn p15_gc_unjoined_sim_completions_return_exactly_to_baseline() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    eval.gc_collect_exact();
    let before = threading_object_count(&mut eval, ThreadingKind::Thread);
    assert_eq!(before, ThreadingObjectCount(1));
    assert_eq!(eval.threads.threads.len(), 1);
    let before_roots = p15_external_root_words(&eval);
    // GNU keeps a created worker linked and live until a release point
    // (src/thread.c:924-925 links, :757+ run_thread waits for the global
    // lock): without one, `(length (all-threads))` stays 4 after three
    // creations (pinned probe 3/3); a blocking wait releases it and the
    // workers exit (sleep-for probe: live=1 3/3). The simulated release point
    // is thread-yield, so the cycle yields and the completed carriers retire.
    for _ in 0..200 {
        eval.eval_str("(progn (make-thread (lambda () nil)) (thread-yield) nil)")
            .expect("unjoined worker executes at the release point");
        assert_eq!(
            eval.threads.threads.len(),
            1,
            "completion must retire at the release point without join"
        );
    }
    eval.gc_collect_exact();
    let after = threading_object_count(&mut eval, ThreadingKind::Thread);
    eprintln!(
        "P15_S2_UNJOINED_SIM objects {}->{} registrations=1 cycles=200",
        before.0, after.0
    );
    assert_eq!(after, before);
    assert_eq!(p15_external_root_words(&eval), before_roots);
}

/// Eight simultaneous carriers fit the unit target's deliberately large
/// RUST_MIN_STACK. P11's native 100-worker acceptance row remains separate
/// and unchanged. A single FIFO yield after each complete creation burst is
/// the product handoff under test, not a retry/poll or serialized creation.
#[test]
fn p15_gc_unjoined_green_bursts_return_exactly_to_baseline() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Green,
        crate::test_utils::unit_runtime(),
    );
    eval.start_green_threads()
        .expect("initialize Green infrastructure before baseline");
    eval.eval_str("(setq p15-unjoined-completed 0)").unwrap();
    eval.gc_collect_exact();
    let before = threading_object_count(&mut eval, ThreadingKind::Thread);
    assert_eq!(before, ThreadingObjectCount(1));
    let before_roots = p15_external_root_words(&eval);
    for burst in 1..=3 {
        eval.eval_str(
            "(progn
            (let ((i 0))
              (while (< i 8)
                (make-thread (lambda () (setq p15-unjoined-completed (1+ p15-unjoined-completed))))
                (setq i (1+ i))))
            (thread-yield)
            nil)",
        )
        .expect("fixed unjoined creation burst and one handoff");
        assert_eq!(
            eval.eval_str("p15-unjoined-completed").unwrap(),
            Value::fixnum(burst * 8)
        );
        assert_eq!(
            eval.threads.threads.len(),
            1,
            "all completed carriers retire their roots"
        );
        eval.gc_collect_exact();
        assert_eq!(
            threading_object_count(&mut eval, ThreadingKind::Thread),
            before
        );
        assert_eq!(p15_external_root_words(&eval), before_roots);
    }
    eprintln!(
        "P15_S2_UNJOINED_GREEN objects 1->1 registrations=1 bursts=3 workers_per_burst=8 joins=0"
    );
    eval.green_teardown();
}

/// GNU thread.c:1004-1031 queues only main-thread transport. Worker signals
/// remain in the target's error fields for thread-join (:985-991,1135-1143).
#[test]
fn p15_worker_signals_never_queue_native_transport() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let native = eval.threads.create_thread(Value::NIL, ThreadName::UNNAMED);
    let worker = eval.threads.thread_handle(native).unwrap();
    let id = eval.threads.get_thread(native).unwrap().id();
    let data = Value::list(vec![Value::fixnum(530)]);
    builtin_thread_signal(&mut eval, vec![worker, Value::symbol("error"), data]).unwrap();
    assert!(
        eval.threads
            .get_thread(native)
            .unwrap()
            .children()
            .stored_events()
            .is_empty()
    );
    let pending = eval
        .threads
        .pending_thread_signal_for_value(worker)
        .unwrap();
    match pending.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "error");
            assert_eq!(signal.data, vec![Value::fixnum(530)]);
        }
        other => panic!("worker signal must remain pending, got {other:?}"),
    }
    let completion = eval
        .threads
        .prepare_thread_completion(id, completion::CompletionExit::Executed)
        .unwrap();
    let _retired = eval.threads.retire_thread_completion(completion);
    assert_eq!(eval.threads.threads.len(), 1);
    assert!(
        eval.threads
            .pending_thread_signal_for_value(worker)
            .is_some()
    );
}

/// GNU thread.c:985-991,1135-1143 retains a finished object's pending
/// signal until observation. Completion may retire the native registration,
/// but must not clear ordinary stored children of a still-referenced handle.
#[test]
fn p15_stored_worker_event_survives_completion_without_external_leases() {
    let mut eval = Context::new_with_threading(
        super::super::eval::ThreadingMode::Sim,
        crate::test_utils::unit_runtime(),
    );
    let native = eval.threads.create_thread(Value::NIL, ThreadName::UNNAMED);
    let worker = eval.threads.thread_handle(native).unwrap();
    let id = eval.threads.get_thread(native).unwrap().id();
    let sender = eval.threads.thread_handle(0).unwrap();
    // SAFETY: sender is a live registry root and the arguments remain live
    // in this installed evaluator until admission finishes.
    let event =
        unsafe { InFlightThreadEvent::share(&eval, sender, Value::NIL, Value::NIL) }.unwrap();
    eval.threads.queue_thread_event(id, &event).unwrap();
    drop(event);
    let completion = eval
        .threads
        .prepare_thread_completion(id, completion::CompletionExit::Executed)
        .unwrap();
    let _retired = eval.threads.retire_thread_completion(completion);
    assert_eq!(eval.threads.threads.len(), 1);
    assert!(eval.tagged_heap.owns_heap_value_for_test(worker));
    // SAFETY: allocation membership was checked above; no collection or yield
    // occurs while this retained Thread-tagged allocation is inspected.
    let payload = unsafe {
        (*worker
            .as_veclike_ptr()
            .unwrap()
            .cast::<neovm_value::tagged::header::ThreadObj>())
        .payload()
    };
    let stored = payload.children().stored_events();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].values(), [sender, Value::NIL, Value::NIL]);
}

#[path = "p15_mailbox_test.rs"]
mod p15_mailbox_tests;

#[path = "p15_reclamation_test.rs"]
mod p15_reclamation_tests;
