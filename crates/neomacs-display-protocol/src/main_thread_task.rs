//! Cooperative main-thread dispatch protocol for host-affine work (such as
//! macOS AppKit/WebKit dynamic modules that require execution on OS Thread 0).
//!
//! Neomacs runs the native GUI event loop (`winit` / AppKit) on Thread 0 while
//! the Lisp evaluator (`Context` + GC heap) lives on a dedicated worker thread.
//! Tasks dispatched through [`MainThreadExecutor`] run on Thread 0 and receive
//! a [`MainThreadPump`] so any synchronous callback back to the evaluator
//! thread can keep servicing incoming host commands (preventing deadlocks when
//! re-entrant Lisp invokes `DisplayHost` or nested main-thread calls).

use std::fmt;

/// Cooperative main-thread host pump supplied to a [`MainThreadTask`].
///
/// While a task running on the OS main thread waits for an evaluator-thread
/// RPC reply, it calls [`Self::pump_until_ready`] so pending host commands
/// (including `RenderCommand`s and nested [`MainThreadTask`]s) continue to be
/// processed on Thread 0 without deadlocking or busy-spinning.
pub trait MainThreadPump {
    /// Service host commands on the current (main) thread until `is_ready()`
    /// returns `true` or the host command channel disconnects.
    fn pump_until_ready(&mut self, is_ready: &dyn Fn() -> bool);
}

/// One-shot task scheduled to run on the OS GUI main thread.
pub struct MainThreadTask {
    run: Box<dyn FnOnce(&mut dyn MainThreadPump) + Send + 'static>,
}

impl MainThreadTask {
    /// Wrap a closure to execute on the OS main thread with access to its
    /// cooperative [`MainThreadPump`].
    pub fn new(run: impl FnOnce(&mut dyn MainThreadPump) + Send + 'static) -> Self {
        Self { run: Box::new(run) }
    }

    /// Execute this task on the OS main thread.
    pub fn run(self, pump: &mut dyn MainThreadPump) {
        (self.run)(pump);
    }
}

impl fmt::Debug for MainThreadTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MainThreadTask(..)")
    }
}

/// Cloneable host handle for scheduling [`MainThreadTask`]s on the OS main
/// thread and waking a parked [`MainThreadPump`].
pub trait MainThreadExecutor: Send + Sync {
    /// Submit `task` to run on the OS main thread and wake its event loop.
    fn dispatch(&self, task: MainThreadTask) -> Result<(), String>;

    /// Wake a main-thread pump blocked inside
    /// [`MainThreadPump::pump_until_ready`] after an evaluator RPC finishes.
    fn wake_pump(&self);
}
