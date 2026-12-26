//! Main-thread finalizer dispatch hook for dynamic-module objects.
//!
//! `UserPtrObj` and `ModuleFunctionObj` created by a macOS AppKit/WebKit
//! dynamic module carry `ModuleThreadAffinity::MainThreadCooperative`.
//! Releasing UI objects from GC sweep on a non-main thread can trigger
//! AppKit/WebKit main-thread assertions (`SIGTRAP`), so GC invokes their
//! `emacs_finalizer` callback through this typed hook whenever a GUI
//! main-thread dispatcher is installed.
//!
//! Per GNU Emacs's `emacs-module.h` contract, `emacs_finalizer` has signature
//! `void (*)(void *)` and must never re-enter `emacs_env`, Lisp, or the GC
//! heap, so synchronous handoff to Thread 0 cannot deadlock against GC.

use super::ModuleThreadAffinity;
use std::ffi::c_void;
use std::sync::{Arc, RwLock};

/// Host-provided dispatcher that runs a main-thread-affine `emacs_finalizer`
/// on OS Thread 0.
///
/// Returns `true` when the dispatcher executed `finalizer(data)` (either
/// inline because the caller is already on Thread 0, or via Thread 0 handoff),
/// or `false` if the GUI event loop has already exited so the caller may fall
/// back to running inline.
pub trait MainThreadFinalizerDispatcher: Send + Sync {
    /// # Safety
    /// `finalizer` and `data` must form a valid `emacs_finalizer` ownership
    /// handoff pair whose callback upholds the GNU `emacs-module.h` finalizer
    /// contract (no `emacs_env` / Lisp / GC re-entry).
    unsafe fn dispatch_finalizer(
        &self,
        finalizer: unsafe extern "C" fn(*mut c_void),
        data: *mut c_void,
    ) -> bool;
}

static MAIN_THREAD_FINALIZER_DISPATCHER: RwLock<Option<Arc<dyn MainThreadFinalizerDispatcher>>> =
    RwLock::new(None);

/// RAII guard restoring the previous [`MainThreadFinalizerDispatcher`] on drop.
pub struct MainThreadFinalizerGuard {
    previous: Option<Arc<dyn MainThreadFinalizerDispatcher>>,
}

impl Drop for MainThreadFinalizerGuard {
    fn drop(&mut self) {
        let mut slot = MAIN_THREAD_FINALIZER_DISPATCHER
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = self.previous.take();
    }
}

/// Install a process-wide [`MainThreadFinalizerDispatcher`] for the lifetime
/// of the returned RAII [`MainThreadFinalizerGuard`].
pub fn install_main_thread_finalizer_dispatcher(
    dispatcher: Arc<dyn MainThreadFinalizerDispatcher>,
) -> MainThreadFinalizerGuard {
    let mut slot = MAIN_THREAD_FINALIZER_DISPATCHER
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = slot.replace(dispatcher);
    MainThreadFinalizerGuard { previous }
}

/// Invoke a dynamic-module `emacs_finalizer` honoring `affinity`.
///
/// # Safety
/// `finalizer` and `data` must be a valid ownership-ending finalizer pair
/// detached from its owning `UserPtrObj` or `ModuleFunctionObj`.
pub(crate) unsafe fn invoke_module_finalizer(
    affinity: ModuleThreadAffinity,
    finalizer: unsafe extern "C" fn(*mut c_void),
    data: *mut c_void,
) {
    match affinity {
        ModuleThreadAffinity::EvaluatorThread => {
            // SAFETY: caller upholds finalizer/data validity and EvaluatorThread
            // affinity requires no cross-thread handoff.
            unsafe { finalizer(data) };
        }
        ModuleThreadAffinity::MainThreadCooperative => {
            let dispatcher = MAIN_THREAD_FINALIZER_DISPATCHER
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(dispatcher) = dispatcher {
                // SAFETY: caller upholds finalizer/data validity.
                if unsafe { dispatcher.dispatch_finalizer(finalizer, data) } {
                    return;
                }
            }
            // No live GUI dispatcher (headless/batch or post-shutdown): run
            // directly so native resources are still released.
            // SAFETY: caller upholds finalizer/data validity.
            unsafe { finalizer(data) };
        }
    }
}
