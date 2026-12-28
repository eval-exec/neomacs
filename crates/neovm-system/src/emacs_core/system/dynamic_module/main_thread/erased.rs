//! The trampoline's two erased handles: one `emacs_env` callback on its way to
//! the evaluator, and Thread 0's current [`MainThreadPump`].
//!
//! Each stores an untyped pointer beside the function that casts it back. Both
//! halves are private to this module and minted by one constructor from one
//! type, so a mismatched pair cannot be built outside it.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use neovm_eval::emacs_core::eval::protocol::{MainThreadExecutor, MainThreadPump};

/// The state of one `emacs_env` callback, owned by the frame waiting for it.
pub(super) enum RpcSlot<F, R> {
    Pending(F),
    /// The body was taken by the evaluator and has not finished.
    Running,
    Returned(R),
    Panicked(Box<dyn Any + Send>),
}

impl<F: FnOnce() -> R, R> RpcSlot<F, R> {
    fn run(&mut self) {
        let Self::Pending(body) = std::mem::replace(self, Self::Running) else {
            unreachable!("an EvalRpcThunk is consumed by its only run");
        };
        *self = match catch_unwind(AssertUnwindSafe(body)) {
            Ok(value) => Self::Returned(value),
            Err(payload) => Self::Panicked(payload),
        };
    }

    /// The callback's value, continuing its panic on this thread if it had one.
    pub(super) fn into_result(self) -> R {
        match self {
            Self::Returned(value) => value,
            Self::Panicked(payload) => resume_unwind(payload),
            Self::Pending(_) | Self::Running => {
                panic!("evaluator RPC completed without populating its result")
            }
        }
    }
}

/// Type-erased one-shot `emacs_env` callback sent from Thread 0 to
/// `neomacs-evaluator`.
pub(super) struct EvalRpcThunk {
    invoke: unsafe fn(*mut ()),
    data: *mut (),
    done: Arc<AtomicBool>,
}

// SAFETY: `EvalRpcThunk` transfers temporary exclusive access to the caller's
// stack-pinned `RpcSlot` from Thread 0 to `neomacs-evaluator` for the
// synchronous extent of one RPC, synchronized by `done` (`Release`/`Acquire`).
unsafe impl Send for EvalRpcThunk {}

impl EvalRpcThunk {
    /// # Safety
    /// SLOT must stay in place, and must not be touched, until `done` reads
    /// `true` with `Ordering::Acquire` or this thunk was never sent.
    pub(super) unsafe fn new<F: FnOnce() -> R, R>(
        slot: &mut RpcSlot<F, R>,
        done: Arc<AtomicBool>,
    ) -> Self {
        /// # Safety
        /// `raw` is the live `RpcSlot<F, R>` of the thunk being run.
        unsafe fn invoke<F: FnOnce() -> R, R>(raw: *mut ()) {
            // SAFETY: `EvalRpcThunk::new` paired this instantiation with `raw`,
            // and its caller leaves the slot alone until `done` is `true`.
            unsafe { &mut *raw.cast::<RpcSlot<F, R>>() }.run();
        }
        Self {
            invoke: invoke::<F, R>,
            data: std::ptr::from_mut(slot).cast::<()>(),
            done,
        }
    }

    /// Run the callback on this thread, then release Thread 0, which is woken
    /// even if the callback unwinds fatally (e.g. a GC-poisoned abort).
    pub(super) fn run(self, executor: &dyn MainThreadExecutor) {
        struct WakeMainOnDrop<'a> {
            done: &'a AtomicBool,
            executor: &'a dyn MainThreadExecutor,
        }

        impl Drop for WakeMainOnDrop<'_> {
            fn drop(&mut self) {
                self.done.store(true, Ordering::Release);
                self.executor.wake_pump();
            }
        }

        let _wake = WakeMainOnDrop {
            done: &self.done,
            executor,
        };
        // SAFETY: `new`'s contract keeps the slot live and untouched until
        // `_wake` stores `done`, and consuming `self` makes this the only run.
        unsafe { (self.invoke)(self.data) };
    }
}

/// Lifetime-erased handle to the current [`MainThreadPump`].
#[derive(Clone, Copy)]
pub(super) struct PumpHandle {
    /// The caller-owned `&mut dyn MainThreadPump` slot on Thread 0's stack.
    slot: *mut (),
    pump_until_ready: unsafe fn(*mut (), &dyn Fn() -> bool),
}

impl PumpHandle {
    /// # Safety
    /// `pump_slot` must stay pinned on Thread 0's stack, and must not be used
    /// directly, for as long as this handle or a copy of it exists.
    pub(super) unsafe fn from_slot(pump_slot: &mut &mut dyn MainThreadPump) -> Self {
        /// # Safety
        /// `raw` is the live slot of a [`PumpHandle`] its caller holds
        /// exclusively.
        unsafe fn trampoline(raw: *mut (), is_ready: &dyn Fn() -> bool) {
            // SAFETY: `from_slot` paired this function with `raw`, and the
            // caller of `PumpHandle::pump_until_ready` has exclusive access.
            let pump: &mut &mut dyn MainThreadPump =
                unsafe { &mut *raw.cast::<&mut dyn MainThreadPump>() };
            pump.pump_until_ready(is_ready);
        }
        Self {
            slot: std::ptr::from_mut(pump_slot).cast::<()>(),
            pump_until_ready: trampoline,
        }
    }

    /// # Safety
    /// No other use of this handle's pump may be active.
    pub(super) unsafe fn pump_until_ready(self, is_ready: &dyn Fn() -> bool) {
        // SAFETY: `from_slot` keeps the slot live; the caller has exclusive
        // access to it.
        unsafe { (self.pump_until_ready)(self.slot, is_ready) };
    }
}
