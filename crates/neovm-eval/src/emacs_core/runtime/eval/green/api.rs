//! GNU's thread primitives in a Green World once its runtime started
//! (ported from F4's `facade_thread_operation`, with GNU's rules from
//! `src/thread.c`). Each runs on the thread holding the Baton, whose
//! `Context::threads` is the World's `ThreadManager`.

use super::{ConditionId, MutexId, ThreadKey, Wait};
use crate::emacs_core::eval::Context;
use crate::emacs_core::threads::{
    CondVarHandle, MutexAcquisition, MutexHandle, MutexRelease, NotificationScope, WaitCondvar,
};
use neovm_value::error::{EvalResult, expect_args, signal};
use neovm_value::value::Value;

pub(crate) fn mutex_depth_exhausted() -> neovm_value::error::Flow {
    crate::emacs_core::threads::mutex_depth_limit_error()
}

impl Context {
    /// Whether thread primitives take the Green path: this owner runs in a
    /// started Green runtime.
    #[doc(hidden)]
    pub fn green_threads_running(&mut self) -> bool {
        self.green_seat().is_some()
    }

    /// Whether this World has a started `GreenRuntime`, including for unseated
    /// parallel owners running a serial turn on the same World so waking
    /// operations (`mutex-unlock`, `condition-notify`, `thread-signal`) wake
    /// blocked Baton-group waiters (L6.7b r1 §4).
    #[doc(hidden)]
    pub fn green_runtime_started(&self) -> bool {
        self.green_runtime_ref().is_some()
    }

    /// The running thread's id in the World's `ThreadManager`.
    pub(crate) fn green_current_id(&mut self) -> u64 {
        self.green_key().map_or(0, ThreadKey::id)
    }

    /// `(thread-yield)`: let every other ready thread run first.
    pub(crate) fn green_thread_yield(&mut self, args: &[Value]) -> EvalResult {
        expect_args("thread-yield", args, 0)?;
        self.green_yield()?;
        Ok(Value::NIL)
    }

    /// `(thread-join THREAD)` (GNU `Fthread_join`, thread.c:1118-1144):
    /// wait for THREAD to end and return its result. An error another
    /// thread injected into THREAD with `thread-signal` is re-raised here,
    /// as snapshotted before the wait; an error THREAD signalled itself is
    /// only `thread-last-error`. An error signalled into this thread ends
    /// the wait.
    pub(crate) fn green_thread_join(&mut self, args: &[Value]) -> EvalResult {
        expect_args("thread-join", args, 1)?;
        let id = crate::emacs_core::threads::expect_thread_id(&self.threads, &args[0])?;
        if id == self.green_current_id() {
            return Err(signal(
                "error",
                vec![Value::string("Cannot join current thread")],
            ));
        }
        let pending = self.threads.pending_thread_signal_for_value(args[0]);
        let key = ThreadKey::from_id(id);
        let control = self.green_control();
        if !control.exited(key) {
            let joiner = self.green_current_id();
            // GNU `thread_join_callback` (src/thread.c:1110-1115) waits only
            // while this thread has no pending error, then its
            // `post_acquire_global_lock` raises one, ahead of the snapshot.
            self.green_blocked_on(args[0], |ctx| {
                ctx.green_in_wait_condvar(WaitCondvar::Join, |ctx| {
                    while !control.exited(key) && !ctx.threads.has_pending_thread_signal(joiner) {
                        ctx.green_wait(Wait::Join(key))?;
                    }
                    Ok(())
                })?;
                ctx.green_raise_pending_signal(ThreadKey::from_id(joiner))
            })?;
        }
        self.threads.join_thread_for_value(args[0]);
        // Join is about the Lisp thread, not the OS carrier: the carrier stays
        // in the pool for the next Lisp thread. `exited(key)` is published
        // after owner retirement; the TLS reset is deferred to that next job.
        if let Some(flow) = pending {
            return Err(flow);
        }
        Ok(self.threads.thread_result_for_value(args[0]))
    }

    /// `(thread-signal THREAD ERROR-SYMBOL DATA)` for a worker thread (GNU
    /// `Fthread_signal`): THREAD raises the error when it next runs. A
    /// `mutex-lock`, `condition-wait`, or `thread-join` ends, because those
    /// waits are `wait_condvar`. A `thread_select` wait is not
    /// (`src/thread.c:974-982`); it runs until its own deadline and the
    /// signal is raised at the reacquire (`:141-154`).
    ///
    /// A main-thread target never reaches here: `builtin_thread_signal`
    /// queues GNU's `THREAD_EVENT` for the command loop first
    /// (`src/thread.c:1002-1021`), exactly as GNU does. That wake stays in
    /// [`Self::green_wake_main_for_thread_event`].
    pub(crate) fn green_thread_signal(
        &mut self,
        thread: Value,
        symbol: Value,
        data: Value,
    ) -> EvalResult {
        let id = crate::emacs_core::threads::expect_thread_id(&self.threads, &thread)?;
        debug_assert_ne!(id, 0, "the main thread receives a THREAD_EVENT");
        self.threads
            .set_thread_error_for_value(thread, symbol, data);
        let key = ThreadKey::from_id(id);
        let control = self.green_control();
        control.raise_parallel_signal_hint(key);
        match control.wait_of(key) {
            Some(Wait::Join(_) | Wait::Mutex(_) | Wait::Condition(_)) => {
                control.wake(key);
            }
            Some(Wait::HostRequest(host_key)) => {
                if control.cancel_parallel_host_request_for_signal(key, host_key) {
                    // Parallel host request handled under `Control::state()`
                    // (F8 pre-dispatch suppression or deferred cancellation).
                } else if let Some(baton) = self.green_seat().and_then(|seat| seat.baton_ref()) {
                    super::host_service::cancel_host_request_for_signal(baton, key, host_key);
                } else {
                    tracing::debug!(
                        target_thread = key.id(),
                        ?host_key,
                        "thread-signal target in Wait::HostRequest without active Baton; \
                         skipping immediate host-request cancel (signal will be raised on next yield)"
                    );
                }
            }
            Some(
                Wait::Runnable
                | Wait::Select { .. }
                | Wait::ParallelActive
                | Wait::ParallelSelect { .. }
                | Wait::Native
                | Wait::Exited,
            )
            | None => {}
        }
        // GNU's `thread_signal_callback` runs for a target with a
        // `wait_condvar`, also one already woken that has not run yet, and
        // ends with the sender's own `post_acquire_global_lock`
        // (src/thread.c:974-982, :1029-1030).
        if self.threads.in_wait_condvar(id) {
            self.deliver_current_turn_signal()?;
        }
        Ok(Value::NIL)
    }

    /// Wake the main thread's `thread_select` wait after a `THREAD_EVENT` was
    /// queued for it.  The event travels through the World-shared manager;
    /// this only makes a main owner parked in `read-event` re-check its input
    /// queue.  No other wait is interrupted: GNU's input event does not end a
    /// join, mutex or condition wait.
    pub(crate) fn green_wake_main_for_thread_event(&mut self) {
        let control = self.green_control();
        let main = ThreadKey::from_id(0);
        if matches!(control.wait_of(main), Some(Wait::Select { .. })) {
            control.wake(main);
        }
        control.nudge_main_mailbox();
    }

    /// `(mutex-lock MUTEX)` (GNU `Fmutex_lock`): take MUTEX, waiting
    /// while another thread holds it, until this thread is signalled.
    pub(crate) fn green_mutex_lock(&mut self, mutex: MutexHandle) -> EvalResult {
        match self.threads.mutex_lock(mutex) {
            MutexAcquisition::Acquired => return Ok(Value::NIL),
            MutexAcquisition::Blocked => {}
            MutexAcquisition::DepthExhausted => return Err(mutex_depth_exhausted()),
        }
        let key = self.green_key().expect("a Green thread");
        self.green_blocked_on(mutex.value(), |ctx| {
            ctx.green_in_wait_condvar(WaitCondvar::Mutex, |ctx| {
                loop {
                    // GNU `lisp_mutex_lock_for_thread`: a signal ends the wait;
                    // `post_acquire_global_lock` raises it.
                    ctx.green_raise_pending_signal(key)?;
                    ctx.green_wait(Wait::Mutex(MutexId::new(mutex.native_key())))?;
                    match ctx.threads.mutex_lock(mutex) {
                        MutexAcquisition::Acquired => return Ok(()),
                        MutexAcquisition::Blocked => {}
                        MutexAcquisition::DepthExhausted => return Err(mutex_depth_exhausted()),
                    }
                }
            })
        })?;
        Ok(Value::NIL)
    }

    /// `(mutex-unlock MUTEX)` once its owner is checked: a release wakes
    /// every thread waiting for the mutex. This thread keeps running.
    pub(crate) fn green_mutex_unlock(&mut self, mutex: MutexHandle) -> EvalResult {
        match self.threads.mutex_unlock_with_waiters(mutex) {
            (MutexRelease::StillLocked, _) => {}
            (MutexRelease::Released, had_waiters) => {
                if had_waiters {
                    self.green_control()
                        .wake_waiting_for(Wait::Mutex(MutexId::new(mutex.native_key())));
                }
                // GNU `mutex_unlock_callback` (src/thread.c:372-378) runs
                // `post_acquire_global_lock` after a release.
                self.deliver_current_turn_signal()?;
            }
            (MutexRelease::NotOwner, _) => {
                return Err(signal(
                    "error",
                    vec![Value::string("Cannot unlock mutex owned by another thread")],
                ));
            }
        }
        Ok(Value::NIL)
    }

    /// `(condition-wait COND)` once this thread is checked to hold COND's
    /// mutex MUTEX (GNU `condition_wait_callback`): release the mutex
    /// whatever its count, wait for a notification unless already
    /// signalled, take the mutex back with its count (even when signalled),
    /// then raise a pending signal.
    pub(crate) fn green_condition_wait(&mut self, condition: CondVarHandle) -> EvalResult {
        super::condition_wait::wait(self, condition)
    }

    /// `(condition-notify COND ALL)` once this thread is checked to hold
    /// COND's mutex: wake one waiting thread, or all of them. GNU releases
    /// and retakes the mutex around the notification without letting
    /// another thread run, so nothing else changes.
    pub(crate) fn green_condition_notify(
        &mut self,
        condition: CondVarHandle,
        scope: NotificationScope,
    ) -> EvalResult {
        let control = self.green_control();
        match scope {
            NotificationScope::All => {
                control.wake_waiting_for(Wait::Condition(ConditionId::new(condition.native_key())));
            }
            NotificationScope::One => {
                control.wake_one_waiting_for(Wait::Condition(ConditionId::new(
                    condition.native_key(),
                )));
            }
        }
        // GNU `condition_notify_callback` ends with
        // `post_acquire_global_lock` (src/thread.c:533).
        self.deliver_current_turn_signal()?;
        Ok(Value::NIL)
    }

    /// `set-standard-case-table` set TABLE: every thread uses it from its
    /// next resume on.
    #[doc(hidden)]
    pub fn green_set_standard_case_table(&mut self, table: Value) {
        if self.green_threads_running() {
            self.with_green_runtime(|runtime| runtime.standard_case_table.set(Some(table)));
        }
    }

    /// GNU `thread_check_current_buffer`, asked by `kill-buffer`: whether
    /// another thread's current buffer is BUFFER and keeps it alive.
    #[doc(hidden)]
    pub fn green_buffer_held(&mut self, buffer: neovm_edit::buffer::BufferId) -> bool {
        self.green_runtime_started() && self.threads.buffer_held_by_other_thread(buffer)
    }

    /// GNU `thread_all_before_buffer_killed`, before `kill-buffer` kills
    /// BUFFER: move every other thread in it to `(other-buffer BUFFER)`.
    #[doc(hidden)]
    pub fn green_before_buffer_killed(
        &mut self,
        buffer: neovm_edit::buffer::BufferId,
    ) -> Result<(), neovm_value::error::Flow> {
        if !self.green_runtime_started() || !self.threads.buffer_current_in_other_thread(buffer) {
            return Ok(());
        }
        let other = crate::emacs_core::eval::buffer_kill::other_buffer_for_killed(
            self,
            buffer,
            Value::make_buffer(buffer),
        )?;
        // GNU's `other-buffer` always finds one, making `*scratch*` if
        // need be; without one the threads keep their buffer.
        if let Some(other) = other {
            self.threads.move_threads_off_killed_buffer(buffer, other);
        }
        Ok(())
    }

    /// Run WAIT with this thread's `thread--blocker` set to OBJECT (GNU's
    /// `event_object`), cleared however it ends.
    pub(crate) fn green_blocked_on(
        &mut self,
        object: Value,
        wait: impl FnOnce(&mut Self) -> Result<(), neovm_value::error::Flow>,
    ) -> Result<(), neovm_value::error::Flow> {
        let id = self.green_current_id();
        self.threads.set_thread_blocker(id, object);
        let result = wait(self);
        self.threads.clear_thread_blocker(id);
        result
    }

    /// Run WAIT inside GNU's `wait_condvar` of KIND (src/thread.c:231-236,
    /// :460-464, :1109-1113): set as this thread enters the wait and cleared
    /// when this thread leaves it, whichever way. In between, a woken thread
    /// that has not run yet still counts as waiting.
    pub(crate) fn green_in_wait_condvar<R>(
        &mut self,
        kind: WaitCondvar,
        wait: impl FnOnce(&mut Self) -> Result<R, neovm_value::error::Flow>,
    ) -> Result<R, neovm_value::error::Flow> {
        let id = self.green_current_id();
        self.threads.set_wait_condvar(id, Some(kind));
        let result = wait(self);
        self.threads.set_wait_condvar(id, None);
        result
    }

    /// Deliver a pending `thread-signal` for the currently executing thread at
    /// a GNU `post_acquire_global_lock` point (`src/thread.c:146-154`):
    /// - For a seated Baton thread, delegates to `green_raise_pending_signal`.
    /// - For an unseated parallel owner inside an active serial turn, checks
    ///   `!self.condition_stack.is_empty()` directly (GNU `handlerlist != NULL`,
    ///   E5.3 D2 / Q6c), drains `ThreadManager`'s pending error, and clears the
    ///   owner's `SignalHint`.
    pub(crate) fn deliver_current_turn_signal(&mut self) -> Result<(), neovm_value::error::Flow> {
        if let Some(key) = self.green_key() {
            return self.green_raise_pending_signal(key);
        }
        if self.in_active_serial_turn() {
            let id = self.threads.current_thread_id();
            let key = ThreadKey::from_id(id);
            return self.deliver_parallel_turn_signal(key);
        }
        Ok(())
    }

    /// GNU `post_acquire_global_lock` (`src/thread.c:146-154`) for a parallel
    /// owner inside a serial turn (E5.3 D2, Q6c). Defers delivery while
    /// `self.condition_stack.is_empty()` (newborn before top-level handler
    /// installation), leaving both `ThreadManager`'s error and `SignalHint`
    /// intact until a handler is installed.
    pub(crate) fn deliver_parallel_turn_signal(
        &mut self,
        key: ThreadKey,
    ) -> Result<(), neovm_value::error::Flow> {
        if self.condition_stack.is_empty() {
            return Ok(());
        }
        if let Some(flow) = self.threads.take_pending_thread_signal(key.id()) {
            if self.green_runtime_started() {
                self.green_control().clear_parallel_signal_hint(key);
            }
            return Err(flow);
        }
        if self.green_runtime_started() {
            self.green_control().clear_parallel_signal_hint(key);
        }
        Ok(())
    }

    /// The runtime's scheduler (reachable from both seated Green threads and
    /// unseated parallel owners running a serial turn on the same Green World).
    pub(crate) fn green_control(&mut self) -> std::sync::Arc<super::scheduler::Control> {
        if let Some(seat) = self.green_seat() {
            std::sync::Arc::clone(&seat.control)
        } else {
            self.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control))
        }
    }

    /// Read-only access to the runtime's scheduler if Green threads have started.
    pub(crate) fn green_control_if_started(
        &self,
    ) -> Option<std::sync::Arc<super::scheduler::Control>> {
        self.green_runtime_started()
            .then(|| self.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control)))
    }
}

/// `make-thread` in a Green World.
#[doc(hidden)]
pub fn green_make_thread(ctx: &mut Context, args: &[Value]) -> EvalResult {
    ctx.green_spawn(args)
}

/// DISPATCH eligibility for `make-thread` in this Context: Green mode. A
/// hosted world (a display or input host attached) is eligible too since S2
/// cut 4c: its workers reach the host over the C4b host-service hop.
/// `None` means the Green path may be taken.
///
/// This is a property of the WORLD, not of the current moment: it must stay
/// true for the whole life of a Green world, or `make-thread` silently falls
/// through to the simulated engine (`threads/mod.rs` `builtin_make_thread`)
/// while the Green runtime is running, and the resulting thread is never
/// scheduled — its body never runs and `thread-join` returns nil with no
/// error. Transient conditions belong in [`green_start_refusal`], which only
/// the start path consults.
#[doc(hidden)]
#[inline]
pub(crate) fn green_dispatch_refusal(ctx: &Context) -> Option<super::GreenStartError> {
    if ctx.threading_mode() != super::super::ThreadingMode::Green {
        return Some(super::GreenStartError::NotGreen);
    }
    // A hosted world (a display or input host attached) runs Green threads
    // (S2 cut 4c): its workers reach the host over the C4b host-service hop.
    None
}

/// START-TIME refusal: the dispatch eligibility above plus the transient
/// conditions that can only be judged at the moment the runtime starts.
///
/// `GcInhibited` lives here and ONLY here. A user hash-test callback
/// (`hash_user_callback.rs`) holds `gc_inhibit_depth > 0` while it runs and may
/// legally call `make-thread` there (GNU `Fmake_thread` just allocates); the
/// start must refuse rather than collect, but dispatch must never be rerouted
/// because of it.
#[doc(hidden)]
#[inline]
pub(crate) fn green_start_refusal(ctx: &Context) -> Option<super::GreenStartError> {
    if let Some(refusal) = green_dispatch_refusal(ctx) {
        return Some(refusal);
    }
    if ctx.gc_inhibit_depth != 0 {
        return Some(super::GreenStartError::GcInhibited);
    }
    None
}

/// Whether `make-thread` takes the Green path: the World may dispatch Green
/// here (see [`green_dispatch_refusal`]) and native admission readiness holds.
#[doc(hidden)]
pub fn green_world(ctx: &Context) -> bool {
    green_dispatch_refusal(ctx).is_none() && ctx.green_admission_readiness().is_ok()
}

impl Context {
    /// Whether this OS thread is driving a native host-service turn for this
    /// World's Green runtime (`MainNativePump::run`). Layout must never run
    /// then: a display pass parked on main's stack keeps its cursor-source
    /// observation in per-OS-thread dynamic scope, and a foreign walk there
    /// would corrupt it (C4b-redisplay R2 invariant I2). A worker laying out on
    /// its own thread while main drives the pump is not inside the turn.
    /// False when no Green runtime exists.
    #[doc(hidden)]
    pub fn in_host_service_turn(&self) -> bool {
        self.green_runtime_ref()
            .as_ref()
            .is_some_and(|runtime| runtime.control.in_host_service_turn())
    }

    /// Hold the host-service marker as if main were driving a service turn.
    /// `None` when this World has no Green runtime yet.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn enter_host_service_turn_for_test(&self) -> Option<HostServiceTurnForTest> {
        let control = std::sync::Arc::clone(&self.green_runtime_ref().as_ref()?.control);
        std::mem::forget(control.enter_host_service_turn());
        Some(HostServiceTurnForTest {
            control,
            thread: std::thread::current().id(),
        })
    }
}

/// Whether this OS thread is driving a host-service turn for any Green
/// runtime in this process. For writers of per-OS-thread display-pass scratch
/// that hold no `Context` (C4b-redisplay R2 I2).
/// `Context::in_host_service_turn` is the per-World form.
#[doc(hidden)]
pub fn host_service_turn_active_here() -> bool {
    super::scheduler::host_service_turn_active_here()
}

/// Test-only holder of the host-service marker; leaving drops the depth.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub struct HostServiceTurnForTest {
    control: std::sync::Arc<super::scheduler::Control>,
    thread: std::thread::ThreadId,
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for HostServiceTurnForTest {
    fn drop(&mut self) {
        // Pair the forgotten scope from `enter_host_service_turn_for_test`.
        drop(self.control.adopt_host_service_turn(self.thread));
    }
}
