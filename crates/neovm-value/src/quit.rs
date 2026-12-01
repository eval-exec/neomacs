//! The cross-thread quit request and the process-wide asynchronous attention
//! word (stage-3b T4.1: moved verbatim from the evaluator).
//!
//! GNU's safe point is `if (!NILP (Vquit_flag) || pending_signals)
//! probably_quit ();` (src/lisp.h:3897-3901): two loads, and everything that
//! can need attention arrives through one of the two words.  This module owns
//! the asynchronous word and the input bridges' quit request; the
//! evaluator's per-`Context` word (`AttentionBit`, `AttentionMask`,
//! `attention_of`) stays in `emacs_core::eval`.
//!
//! The thread-local slot is the ONE definition, moved out of the evaluator's
//! `thread_local!` block: its TLS table entry is re-pathed here, not added to,
//! so PT_TLS size is unchanged.  The evaluator keeps its paths through
//! re-exports (`QuitRequest`, `ASYNC_ATTENTION`, `AsyncSource`,
//! `tls_quit_pending`).

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

/// A process-wide asynchronous poll source: GNU's `pending_signals`
/// (src/keyboard.c:105) generalized to the things that arrive from other
/// threads or from signal context.  Each owns one bit of [`ASYNC_ATTENTION`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum AsyncSource {
    /// The Lisp profiler's watchdog asked for a sample
    /// (`Context::profiler_sample_tick` consumes it).
    ProfilerTick = 1 << 0,
    /// A handled OS signal is pending (`os_signal::drain_pending_os_signals`
    /// consumes it).
    OsSignal = 1 << 1,
}

/// Bits 8..32 of [`ASYNC_ATTENTION`] count the raised [`QuitRequest`]s of the
/// process. Only a lowered-to-raised transition adds a unit and only a
/// raised-to-lowered one removes it, so the count never drifts.
const QUIT_REQUEST_UNIT: u32 = 1 << 8;

/// The word behind [`ASYNC_ATTENTION`], on a cache line of its own: other
/// threads and signal handlers write it, the evaluator reads it at every
/// safe point.
#[repr(C, align(64))]
#[doc(hidden)]
pub struct AsyncAttention {
    word: AtomicU32,
}

/// Nonzero while any asynchronous source may need a safe point's attention.
/// A set bit is a hint: the slow path re-derives the exact answer from each
/// source's own state, so a stale bit costs one cold trip, never a lost event.
pub static ASYNC_ATTENTION: AsyncAttention = AsyncAttention {
    word: AtomicU32::new(0),
};

impl AsyncAttention {
    /// The safe point's fast test: zero means nothing asynchronous is due.
    #[inline(always)]
    pub fn load(&self) -> u32 {
        self.word.load(Ordering::Relaxed)
    }

    /// Raise SOURCE.  One lock-free atomic RMW (`lock or`), so it is
    /// async-signal-safe: `os_signal`'s handler calls it.
    ///
    /// Signed exact-caller row: the profiler watchdog and the OS-signal
    /// bridge.
    #[doc(hidden)]
    #[inline(always)]
    pub fn raise(&self, source: AsyncSource) {
        self.word.fetch_or(source as u32, Ordering::Release);
    }

    /// Lower SOURCE; true when it was raised.
    ///
    /// Signed exact-caller row: the profiler drain and the OS-signal drain.
    #[doc(hidden)]
    #[inline]
    pub fn take(&self, source: AsyncSource) -> bool {
        self.word.fetch_and(!(source as u32), Ordering::AcqRel) & source as u32 != 0
    }

    /// Whether SOURCE is raised, without consuming it.
    #[inline(always)]
    pub fn is_raised(&self, source: AsyncSource) -> bool {
        self.load() & source as u32 != 0
    }

    /// The word's address, for compiled code that inlines the safe point's
    /// fast test.  Only JIT code may bake it (an AOT artifact outlives the
    /// process whose address it would carry).
    ///
    /// Signed exact-caller row: the JIT lowering paths.
    #[doc(hidden)]
    pub fn addr(&self) -> usize {
        std::ptr::from_ref(&self.word) as usize
    }

    /// How many raised quit requests the word counts.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn raised_quit_requests_for_test(&self) -> u32 {
        self.load() / QUIT_REQUEST_UNIT
    }
}

/// The cross-thread C-g request.
///
/// GNU's `handle_interrupt` writes `Vquit_flag = Qt` from the signal handler
/// (src/keyboard.c:12719).  Neomacs's input-bridge threads cannot reach the
/// `Context`, so they raise this instead, and the next safe point drains it
/// into `quit-flag` (`Context::maybe_quit_slow`).
///
/// The flag itself is private: [`QuitRequest::request`] is the only way
/// another thread can raise it, and it also counts the raise in
/// [`ASYNC_ATTENTION`], which is the word every safe point tests.
#[derive(Clone, Debug)]
pub struct QuitRequest(Arc<QuitRequestCell>);

#[derive(Debug)]
struct QuitRequestCell {
    /// Count of unread cross-thread quit-char interrupts since the evaluator
    /// last drained them. Nonzero iff this cell holds one `QUIT_REQUEST_UNIT`
    /// in [`ASYNC_ATTENTION`].
    pending_count: AtomicU32,
    /// GNU `force_quit_count` (`src/keyboard.c:12601,12715-12719`): consecutive
    /// quit interrupts while `quit-flag` stayed non-nil; reaching 3 clears
    /// `inhibit-quit`.
    force_quit_count: AtomicU32,
    /// Live GNU `quit_char` (`src/keyboard.c:214,12940`) mirrored for input
    /// producers so every GUI/TTY producer intercepts the active quit
    /// character instead of hardcoded `C-g` (`7`).
    quit_char: AtomicI64,
}

impl QuitRequest {
    /// A lowered request with GNU's default quit character (`C-g` = 7).
    pub fn new() -> Self {
        Self(Arc::new(QuitRequestCell {
            pending_count: AtomicU32::new(0),
            force_quit_count: AtomicU32::new(0),
            quit_char: AtomicI64::new(7),
        }))
    }

    /// The active GNU `quit_char` (`0..=0o377`) observed by input producers.
    #[inline(always)]
    pub fn quit_char(&self) -> i64 {
        self.0.quit_char.load(Ordering::Relaxed)
    }

    /// Mirror a `set-quit-char` / `set-input-mode` update to all producers.
    #[inline(always)]
    pub fn set_quit_char(&self, quit: i64) {
        self.0.quit_char.store(quit & 0o377, Ordering::Relaxed);
    }

    /// Raise the request `count` times (the input-bridge threads, on one or
    /// more `C-g` presses).
    ///
    /// The count goes up before the attention unit, so a safe point that sees
    /// the unit finds the count; one that polls in between notices the request
    /// at its next poll, which is GNU's own latency ("the next maybe_quit").
    /// Each press increments `pending_count` so rapid triple-C-g presses (and
    /// multi-0x07 `RawTtyBytes` chunks) are preserved for GNU's
    /// `force_quit_count == 3` rule, while adding at most one
    /// `QUIT_REQUEST_UNIT` per raised cell in [`ASYNC_ATTENTION`].
    pub fn request_n(&self, count: u32) {
        if count == 0 {
            return;
        }
        let prev = self
            .0
            .pending_count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(n.saturating_add(count))
            })
            .unwrap_or_else(|n| n);
        if prev == 0 {
            ASYNC_ATTENTION
                .word
                .fetch_add(QUIT_REQUEST_UNIT, Ordering::Release);
        }
    }

    /// Raise the request once (the input-bridge threads, on a C-g).
    pub fn request(&self) {
        self.request_n(1);
    }

    /// Whether the request is raised, without consuming it.
    ///
    /// Signed exact-caller rows besides the poll reader: the evaluator's
    /// quit-request tests.
    #[doc(hidden)]
    #[inline(always)]
    pub fn is_requested(&self) -> bool {
        self.0.pending_count.load(Ordering::Relaxed) != 0
    }

    /// Consume one pending cross-thread quit press when `read_char` reads the
    /// corresponding queued input event, releasing the [`ASYNC_ATTENTION`]
    /// unit if the pending count drops to zero. Returns `true` if a bridge
    /// press was pending and consumed.
    ///
    /// Signed exact-caller row: `Context::request_quit_from_keyboard_input`.
    #[doc(hidden)]
    #[inline]
    pub fn consume_one(&self) -> bool {
        match self
            .0
            .pending_count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
        {
            Ok(1) => {
                ASYNC_ATTENTION
                    .word
                    .fetch_sub(QUIT_REQUEST_UNIT, Ordering::Release);
                true
            }
            Ok(_) => true,
            Err(_) => false,
        }
    }

    /// Current GNU `force_quit_count` value for tests.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn force_quit_count_for_test(&self) -> u32 {
        self.0.force_quit_count.load(Ordering::Relaxed)
    }

    /// Consume all pending cross-thread quit presses on the evaluator thread,
    /// returning how many C-g presses were queued since the last drain.
    ///
    /// Signed exact-caller row: `Context::maybe_quit_slow`.
    #[doc(hidden)]
    #[inline]
    pub fn take_count(&self) -> u32 {
        let count = self.0.pending_count.swap(0, Ordering::AcqRel);
        if count != 0 {
            ASYNC_ATTENTION
                .word
                .fetch_sub(QUIT_REQUEST_UNIT, Ordering::Release);
        }
        count
    }

    /// Consume the request on the evaluator thread: true when it was raised.
    ///
    /// Signed exact-caller row: `Context::maybe_quit_slow` and quit tests.
    #[doc(hidden)]
    #[inline]
    pub fn take(&self) -> bool {
        self.take_count() != 0
    }

    /// Advance GNU's `force_quit_count` (`src/keyboard.c:12715-12716`) for one
    /// quit-character interrupt on the evaluator thread and return the new
    /// count.
    #[doc(hidden)]
    #[inline]
    pub fn record_force_quit_press(&self, quit_flag_is_nil: bool) -> u32 {
        let count = if quit_flag_is_nil {
            1
        } else {
            self.0
                .force_quit_count
                .load(Ordering::Relaxed)
                .saturating_add(1)
        };
        self.0.force_quit_count.store(count, Ordering::Relaxed);
        count
    }

    /// Lower the request without looking at it.
    ///
    /// Signed exact-caller row: `Context::maybe_quit_slow`'s clear path.
    #[doc(hidden)]
    #[inline]
    pub fn clear(&self) {
        let _ = self.take_count();
        self.0.force_quit_count.store(0, Ordering::Relaxed);
    }
}

impl Default for QuitRequest {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for QuitRequestCell {
    /// The last handle is gone while the request is raised: nobody can take
    /// it any more, so release its unit of [`ASYNC_ATTENTION`].
    fn drop(&mut self) {
        if *self.pending_count.get_mut() != 0 {
            ASYNC_ATTENTION
                .word
                .fetch_sub(QUIT_REQUEST_UNIT, Ordering::Release);
        }
    }
}

thread_local! {
    /// Thread-local handle to the active `Context::quit_requested`
    /// atomic. Installed by `Context::setup_thread_locals`, read by
    /// leaf functions (e.g. the regex matcher) that need a cheap quit
    /// check without threading `&mut Context` through their signature.
    /// Mirrors the call site shape of GNU's `maybe_quit()` — reachable
    /// from anywhere without an explicit context pointer.
    ///
    /// This is the one definition of the slot (stage-3b T4.1); the
    /// evaluator's TLS block no longer declares it.
    static QUIT_REQUESTED_TLS: RefCell<Option<QuitRequest>> = const { RefCell::new(None) };
}

/// Check whether a quit is pending without needing `&mut Context`.
/// The regex matcher calls this at jump/fail sites, mirroring GNU's
/// `regex-emacs.c:4901,5236`. When it returns `true`, the caller
/// should unwind its work so the next `maybe_quit()` poll can promote
/// the pending flag to a `quit` signal.
#[inline]
pub fn quit_pending() -> bool {
    QUIT_REQUESTED_TLS.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(QuitRequest::is_requested)
    })
}

/// Install the active quit-request flag on this thread.
///
/// Signed exact-caller row: `Context::setup_thread_locals_inner`
/// (`gc_pacing.rs`).  Same slot and body as the evaluator-local write this
/// replaces.
#[doc(hidden)]
pub fn install_quit_requested_tls(flag: QuitRequest) {
    QUIT_REQUESTED_TLS.with(|cell| *cell.borrow_mut() = Some(flag));
}

/// Forget the thread's quit-request flag.
///
/// Signed exact-caller row: `carrier park` (`eval::park_carrier_tls`).
#[doc(hidden)]
pub fn clear_quit_requested_tls() {
    QUIT_REQUESTED_TLS.with(|slot| *slot.borrow_mut() = None);
}

/// Mix the slot's installed-ness into the carrier TLS fingerprint.
///
/// Signed exact-caller row: `eval::carrier_tls_fingerprint`.  The slot is the
/// same one the evaluator fingerprinted before the move.
#[doc(hidden)]
pub fn mix_quit_requested_tls_fingerprint(hash: &mut u64) {
    crate::tls_fingerprint::mix(
        hash,
        QUIT_REQUESTED_TLS.with(|slot| slot.borrow().is_some() as u64),
    );
}

/// Install a quit-request flag for the current thread. CCL polls this the
/// way GNU's driver polls `Vquit_flag`. The flag is not cleared by CCL.
///
/// Engine tests (CCL, DFA) use this without a `Context`; the crate-boundary
/// rule gates the helper on `test-support` because plain `cfg(test)` is off
/// for a dependency crate.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn install_quit_requested_for_test(pending: bool) -> QuitRequest {
    let flag = QuitRequest::new();
    if pending {
        flag.request();
    }
    QUIT_REQUESTED_TLS.with(|cell| *cell.borrow_mut() = Some(flag.clone()));
    flag
}

#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn clear_quit_requested_for_test() {
    QUIT_REQUESTED_TLS.with(|cell| *cell.borrow_mut() = None);
}

/// Hold a reader on the quit slot for the closure. The source-shell refusal
/// test uses this to prove a live loan retains the original Context.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn with_quit_requested_slot_borrowed_for_test<R>(body: impl FnOnce() -> R) -> R {
    QUIT_REQUESTED_TLS.with(|slot| {
        let _reader = slot.borrow();
        body()
    })
}

#[doc(hidden)]
pub mod quit_detach;
