//! The evaluator's operand-stack root, and a quit a GC-free shim has not searched.
//!
//! GNU `quit` is continuable (`src/eval.c:1934`, `signal_or_quit` at
//! `2055-2060`): the debugger may return and execution continues. That runs
//! Lisp (`signal-hook-function`, `handler-bind`, the debugger) and can
//! collect. A JIT shim whose generated caller has not rooted the residual
//! operand stack must not run that Lisp. It polls with [`Context::maybe_quit_no_lisp`],
//! stashes an [`UnsearchedQuit`] when the flag would enter `process_quit_flag`,
//! and returns to the rooted generic path. [`Context::maybe_quit`] is the only
//! poll that runs Lisp, and only while a [`RootedScope`] from the installed
//! evaluator root is live.

use std::cell::RefCell;

use neovm_value::value::Value;

use super::Context;

std::thread_local! {
    static INSTALL: std::cell::Cell<Install> = const {
        std::cell::Cell::new(Install {
            depth: 0,
            generation: 1,
            suspended: 0,
        })
    };
    /// The quit a GC-free shim consumed and has not yet dispatched.
    /// Traced from [`collect_unsearched_quit_root`].
    static UNSEARCHED_QUIT: RefCell<Option<UnsearchedQuit>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy)]
struct Install {
    depth: u32,
    generation: u64,
    suspended: u32,
}

/// Token minted from the evaluator's installed operand-stack root.
///
/// The fields are private. [`RootedScope::current`] reads the installed
/// generation; it does not borrow [`Context`]. A shim suspends the install,
/// which bumps the generation, so a token copied earlier cannot authorize
/// Lisp until the shim returns.
#[derive(Clone, Copy, Debug)]
pub struct RootedScope {
    generation: u64,
}

impl RootedScope {
    /// Install the root when this thread has a live `Context` and no shim has
    /// suspended it. Idempotent. A suspended install is left suspended.
    pub(crate) fn ensure_installed() {
        INSTALL.with(|slot| {
            let mut install = slot.get();
            if install.suspended == 0 && install.depth == 0 {
                install.depth = 1;
                slot.set(install);
            }
        });
    }

    /// The token for the root this thread has installed.
    ///
    /// # Panics
    /// When no evaluator root is installed, or a GC-free shim has suspended it.
    #[inline]
    pub fn current() -> Self {
        INSTALL.with(|slot| {
            let install = slot.get();
            assert!(
                install.suspended == 0 && install.depth > 0,
                "RootedScope::current requires the evaluator operand-stack root"
            );
            Self {
                generation: install.generation,
            }
        })
    }

    /// Refuse Lisp when this token is not the installed root.
    ///
    /// # Panics
    /// When the token was copied across a shim suspend, or the root is not installed.
    #[inline]
    pub fn authorize(self) {
        INSTALL.with(|slot| {
            let install = slot.get();
            assert!(
                install.suspended == 0
                    && install.depth > 0
                    && install.generation == self.generation,
                "RootedScope does not authorize Lisp; the evaluator root is suspended or was replaced"
            );
        });
    }

    /// Suspend the root for a GC-free shim body. Drop resumes it.
    pub(crate) fn suspend() -> SuspendGuard {
        INSTALL.with(|slot| {
            let mut install = slot.get();
            install.suspended = install.suspended.saturating_add(1);
            install.depth = 0;
            install.generation = install.generation.wrapping_add(1);
            slot.set(install);
        });
        SuspendGuard { _private: () }
    }
}

/// Restores the evaluator root when a GC-free shim returns.
pub(crate) struct SuspendGuard {
    _private: (),
}

impl Drop for SuspendGuard {
    fn drop(&mut self) {
        INSTALL.with(|slot| {
            let mut install = slot.get();
            install.suspended = install.suspended.saturating_sub(1);
            if install.suspended == 0 {
                install.depth = 1;
            }
            slot.set(install);
        });
    }
}

/// What [`Context::maybe_quit`] did.
///
/// [`QuitOutcome::Continued`] is "keep going": no quit, or `quit()` after the
/// debugger returned (`src/eval.c:2055-2060`). [`QuitOutcome::Propagate`] is
/// the searched quit. `Err` stays a throw, `kill-emacs`, or a signal the
/// debugger itself raised.
#[derive(Debug)]
pub enum QuitOutcome {
    Continued,
    Propagate(neovm_value::error::Flow),
}

impl QuitOutcome {
    /// Today's `Result<(), Flow>` shape: continue is `Ok`, a quit propagates.
    #[inline]
    pub fn into_result(self) -> Result<(), neovm_value::error::Flow> {
        match self {
            Self::Continued => Ok(()),
            Self::Propagate(flow) => Err(flow),
        }
    }
}

/// A quit flag taken by a GC-free shim. Lisp has not searched it.
///
/// Dropping an armed value without [`UnsearchedQuit::stash`] or a dispatch
/// take is a leak. Tests panic. Other builds `debug_assert` so process-lifetime
/// thread-local drop does not abort a release process.
#[derive(Debug)]
pub struct UnsearchedQuit {
    flag: Value,
    heap_identity: usize,
    armed: bool,
}

impl UnsearchedQuit {
    pub(crate) fn arm(flag: Value) -> Self {
        Self {
            flag,
            heap_identity: neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0),
            armed: true,
        }
    }

    /// Move this quit into the thread-local slot the rooted poll dispatches.
    ///
    /// A second stash while one is held drops the first one armed.
    pub fn stash(mut self) {
        self.armed = false;
        let flag = self.flag;
        let heap_identity = self.heap_identity;
        UNSEARCHED_QUIT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(previous) = slot.take() {
                drop(previous);
            }
            *slot = Some(Self {
                flag,
                heap_identity,
                armed: true,
            });
        });
    }
}

impl Drop for UnsearchedQuit {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        #[cfg(any(test, feature = "test-support"))]
        panic!("unsearched quit dropped without dispatch");
        #[cfg(not(any(test, feature = "test-support")))]
        debug_assert!(false, "unsearched quit dropped without dispatch");
    }
}

/// Answer of the GC-free quit poll.
///
/// The name is not [`neovm_value::poll_due::QuitPoll`]: that identifier is
/// already the rooted poll trait.
#[derive(Debug)]
pub enum UnsearchedQuitPoll {
    /// No quit to search. The shim may keep the fast path.
    Clear,
    /// Profiler, OS signal, termination, epoch reclaim, a pending `QuitRequest`
    /// that has not been claimed, or a `throw-on-input` poll. Nothing was
    /// consumed. The rooted path runs the full poll.
    DeferToRoot,
    /// `quit-flag` was consumed. The caller must [`UnsearchedQuit::stash`] it
    /// or the drop bomb fires. The rooted path dispatches it once.
    Pending(UnsearchedQuit),
}

/// Take the stashed quit, disarmed, so its drop does not bomb.
pub(crate) fn take_unsearched_quit() -> Option<Value> {
    UNSEARCHED_QUIT.with(|slot| {
        slot.borrow_mut().take().map(|mut quit| {
            quit.armed = false;
            quit.flag
        })
    })
}

/// Carrier park. The install generation and the stashed quit belong to the
/// owner who polled. A reused thread must not keep either: a stale
/// [`RootedScope`] would authorize Lisp, and the flag is a heap root.
pub(crate) fn park_carrier_tls() {
    INSTALL.with(|cell| {
        let install = cell.get();
        cell.set(Install {
            depth: 0,
            generation: install.generation.wrapping_add(1),
            suspended: 0,
        });
    });
    UNSEARCHED_QUIT.with(|slot| {
        if let Some(mut quit) = slot.borrow_mut().take() {
            quit.armed = false;
        }
    });
}

/// Debug-only fingerprint of the install counters and whether a quit is stashed.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    INSTALL.with(|cell| {
        let install = cell.get();
        neovm_value::tls_fingerprint::mix(h, install.depth as u64);
        neovm_value::tls_fingerprint::mix(h, install.generation);
        neovm_value::tls_fingerprint::mix(h, install.suspended as u64);
    });
    UNSEARCHED_QUIT.with(|slot| {
        neovm_value::tls_fingerprint::mix(h, u64::from(slot.borrow().is_some()));
    });
}

/// Trace the stashed flag when it is a heap object of this collection.
pub(crate) fn collect_unsearched_quit_root(heap_id: usize, roots: &mut Vec<Value>) {
    UNSEARCHED_QUIT.with(|slot| {
        let borrowed = slot.borrow();
        let Some(quit) = borrowed.as_ref() else {
            return;
        };
        if quit.flag.is_heap_object()
            && (quit.heap_identity == heap_id || (quit.heap_identity == 0 && heap_id == 0))
        {
            roots.push(quit.flag);
        }
    });
}

impl Context {
    /// Quit poll that does not run Lisp and does not allocate.
    ///
    /// GNU's fast test ignores `inhibit-quit` (`src/eval.c` `probably_quit`,
    /// and the `maybe_quit` macro). A set `quit-flag` with `inhibit-quit`
    /// non-nil is [`UnsearchedQuitPoll::Clear`]: the flag stays, and the shim
    /// continues. A flag that would enter `process_quit_flag` is consumed into
    /// [`UnsearchedQuitPoll::Pending`]. Anything that would run Lisp before
    /// that (the claim loop's tty escape, a profiler tick, an OS signal,
    /// termination, epoch reclaim, `throw-on-input`) is
    /// [`UnsearchedQuitPoll::DeferToRoot`].
    pub fn maybe_quit_no_lisp(&mut self) -> UnsearchedQuitPoll {
        if self.maybe_quit_hot_ok() {
            return UnsearchedQuitPoll::Clear;
        }
        if self.quit_attention_needs_rooted_lisp() {
            return UnsearchedQuitPoll::DeferToRoot;
        }
        if self.quit_flag.is_nil() || self.is_inhibit_quit_live() {
            return UnsearchedQuitPoll::Clear;
        }
        let flag = self.quit_flag;
        self.overwrite_owned_quit_flag(Value::NIL);
        UnsearchedQuitPoll::Pending(UnsearchedQuit::arm(flag))
    }

    /// Attention that [`Self::maybe_quit_slow`] would service by running Lisp
    /// or reclaiming, or a `QuitRequest` that has not yet been written into
    /// `quit-flag`.
    fn quit_attention_needs_rooted_lisp(&self) -> bool {
        const LISP_ASYNC: u32 = (neovm_value::quit::AsyncSource::ProfilerTick as u32)
            | (neovm_value::quit::AsyncSource::OsSignal as u32)
            | (neovm_value::quit::AsyncSource::TerminationSignal as u32)
            | (neovm_value::quit::AsyncSource::EpochAdvance as u32);
        if neovm_value::quit::ASYNC_ATTENTION.load() & LISP_ASYNC != 0 {
            return true;
        }
        if crate::emacs_core::eval::input_hooks::os_signal_pending() {
            return true;
        }
        // `owned_pending` is the production read (#18052): it does not consume
        // the press, and it honours deferral to Main and the read_char baseline.
        // `is_requested` is test-only and ignores both.
        if self.quit_requested.owned_pending() != 0 {
            return true;
        }
        self.has_throw_on_input_poll_source()
    }
}
