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
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

// All shipped Neomacs targets (`x86_64` and `aarch64` on Linux/macOS/Windows)
// are 64-bit little-endian; this compile-time check guards the low32 alias.
const _: () = assert!(
    cfg!(target_has_atomic = "64") && cfg!(target_endian = "little"),
    "AsyncAttention assumes 64-bit little-endian atomics so low32_addr() aliases the low half"
);

mod sync {
    pub(super) use std::sync::atomic::{AtomicU64, Ordering};
}

mod main_poll_protocol;

use main_poll_protocol::{AsyncAttentionWord, QuitPendingProtocol, count_of, epoch_of};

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

/// The word behind [`ASYNC_ATTENTION`], on a cache line of its own: other
/// threads and signal handlers write it, the evaluator reads it at every
/// safe point.
///
/// The low 32 bits carry `ProfilerTick`, `OsSignal`, and raised
/// `QuitRequest` units (matching legacy 32-bit `load()` / `addr()` reads on
/// little-endian targets). The high 32 bits carry open-era `RingWaiter`
/// attention units so Main's compiled `nmjit` loops poll every async source
/// with a single 64-bit load (`main_poll_word_ptr`).
#[repr(C, align(64))]
#[doc(hidden)]
pub struct AsyncAttention {
    word: AsyncAttentionWord,
}

/// Nonzero while any asynchronous source may need a safe point's attention.
/// A set bit is a hint: the slow path re-derives the exact answer from each
/// source's own state, so a stale bit costs one cold trip, never a lost event.
pub static ASYNC_ATTENTION: AsyncAttention = AsyncAttention {
    word: AsyncAttentionWord::from_raw(AtomicU64::new(0)),
};

impl AsyncAttention {
    /// The safe point's fast test: zero means nothing asynchronous is due in
    /// the low 32 bits (`ProfilerTick`, `OsSignal`, raised `QuitRequest`s).
    #[inline(always)]
    pub fn load(&self) -> u32 {
        self.word.load_low32()
    }

    /// Full 64-bit Main poll view (low 32 bits + high-32 open-era
    /// `RingWaiter` units).
    #[doc(hidden)]
    #[inline(always)]
    pub fn load_main_poll(&self) -> u64 {
        self.word.load_full()
    }

    /// Read-only raw pointer to the cacheline-isolated 64-bit unified Main
    /// poll word (`*const u64`, never `&AtomicU64`) for compiled `nmjit`
    /// safepoints on Main.
    ///
    /// Covers every async source in one 64-bit load: `C-g` / triple-`C-g`
    /// (`QuitRequest`), `ProfilerTick`, handled `OsSignal` and fatal
    /// termination signals (`SIGTERM` -> `kill-emacs`), and open-era
    /// `RingWaiter` wakes.
    #[doc(hidden)]
    #[inline(always)]
    pub fn main_poll_word_ptr(&self) -> *const u64 {
        self.word.main_poll_word_ptr()
    }

    /// Raise SOURCE.  One lock-free atomic RMW (`lock or`), so it is
    /// async-signal-safe: `os_signal`'s handler calls it.
    ///
    /// Signed exact-caller row: the profiler watchdog and the OS-signal
    /// bridge.
    #[doc(hidden)]
    #[inline(always)]
    pub fn raise(&self, source: AsyncSource) {
        self.word.raise_bit(source as u32);
    }

    /// Lower SOURCE; true when it was raised.
    ///
    /// Signed exact-caller row: the profiler drain and the OS-signal drain.
    #[doc(hidden)]
    #[inline]
    pub fn take(&self, source: AsyncSource) -> bool {
        self.word.take_bit(source as u32)
    }

    /// Whether SOURCE is raised, without consuming it.
    #[inline(always)]
    pub fn is_raised(&self, source: AsyncSource) -> bool {
        self.word.is_bit_raised(source as u32)
    }

    /// Raise one open-era `RingWaiter` attention unit in bits `32..64`.
    /// Called only on a lowered-to-raised transition of a `RingWaiter`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn raise_ring_waiter(&self) {
        self.word.raise_ring_waiter();
    }

    /// Lower one open-era `RingWaiter` attention unit in bits `32..64`.
    /// Called only on a raised-to-lowered transition (or `Drop` while raised)
    /// of a `RingWaiter`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn clear_ring_waiter(&self) {
        self.word.clear_ring_waiter();
    }

    /// The word's address, for compiled code that inlines the safe point's
    /// fast test (`uload32` of the low 32 bits on little-endian targets).
    /// Only JIT code may bake it (an AOT artifact outlives the process whose
    /// address it would carry).
    ///
    /// Signed exact-caller row: the JIT lowering paths.
    #[doc(hidden)]
    pub fn addr(&self) -> usize {
        self.word.low32_addr()
    }

    /// How many raised quit requests the word counts.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn raised_quit_requests_for_test(&self) -> u32 {
        self.word.raised_quit_requests()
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
    /// One word: the request epoch in the high half and the count of unread
    /// cross-thread quit-char interrupts since the evaluator last drained them
    /// in the low half. The count is nonzero iff this cell holds one
    /// `QUIT_REQUEST_UNIT` in [`ASYNC_ATTENTION`]. The epoch moves on every
    /// raise, so a reader that decided who owns the pending presses against
    /// one [`QuitObservation`] can take them only if no press landed since
    /// ([`QuitRequest::take_if_epoch`]). GNU has one global `Vquit_flag`; the
    /// epoch is what lets several threads share it without a window between
    /// observing it and consuming it.
    protocol: QuitPendingProtocol,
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
            protocol: QuitPendingProtocol::new(),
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
        self.0.protocol.request_n(count, &ASYNC_ATTENTION.word);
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
        count_of(self.0.protocol.pending.load(Ordering::Relaxed)) != 0
    }

    /// One load of the epoch and the pending count together.
    ///
    /// A reader that must decide who owns the pending presses (the idle
    /// `read_char` reader against the scheduler's runnable set) decides on
    /// this observation and then consumes with [`Self::take_if_epoch`], so a
    /// press that lands after the decision is never taken under it.
    #[doc(hidden)]
    #[inline]
    pub fn observe(&self) -> QuitObservation {
        let word = self.0.protocol.pending.load(Ordering::Acquire);
        QuitObservation {
            epoch: epoch_of(word),
            pending: count_of(word),
        }
    }

    /// Consume every pending press, but only if no raise happened since
    /// `epoch` was observed. `None` means the epoch moved: nothing was taken
    /// and the caller must observe and decide again. `Some(n)` is the number
    /// taken (possibly 0).
    #[doc(hidden)]
    #[inline]
    pub fn take_if_epoch(&self, epoch: u32) -> Option<u32> {
        self.0.protocol.take_if_epoch(epoch, &ASYNC_ATTENTION.word)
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
        self.0.protocol.consume_one(&ASYNC_ATTENTION.word)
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
        self.0.protocol.take_count(&ASYNC_ATTENTION.word)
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

/// One observation of a [`QuitRequest`]: the raise epoch and the pending
/// count, read together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuitObservation {
    /// Moves on every raise. Equal epochs mean no press landed in between.
    pub epoch: u32,
    /// Unread presses at the observation.
    pub pending: u32,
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
        if count_of(*self.protocol.pending.get_mut()) != 0 {
            ASYNC_ATTENTION.word.sub_quit_unit();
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

#[cfg(test)]
mod epoch_tests {
    use super::*;

    #[test]
    fn every_raise_moves_the_epoch_and_the_count_travels_with_it() {
        let request = QuitRequest::new();
        let start = request.observe();
        assert_eq!(start.pending, 0);
        request.request_n(2);
        let raised = request.observe();
        assert_eq!(raised.epoch, start.epoch.wrapping_add(1));
        assert_eq!(raised.pending, 2);
        request.request();
        let again = request.observe();
        assert_eq!(again.epoch, raised.epoch.wrapping_add(1));
        assert_eq!(again.pending, 3);
        // Consuming never moves the epoch: only a raise does.
        assert!(request.consume_one());
        assert_eq!(request.observe().epoch, again.epoch);
        assert_eq!(request.take_count(), 2);
        assert_eq!(
            request.observe(),
            QuitObservation {
                epoch: again.epoch,
                pending: 0
            }
        );
    }

    #[test]
    fn take_if_epoch_takes_everything_under_the_observed_epoch() {
        let request = QuitRequest::new();
        request.request_n(3);
        let seen = request.observe();
        assert!(request.is_requested());
        assert_eq!(request.take_if_epoch(seen.epoch), Some(3));
        assert!(!request.is_requested());
        // The same epoch with nothing pending is a take of zero, not a miss.
        assert_eq!(request.take_if_epoch(seen.epoch), Some(0));
    }

    #[test]
    fn a_press_after_the_observation_makes_take_if_epoch_miss_and_leaves_everything() {
        let request = QuitRequest::new();
        request.request();
        let seen = request.observe();
        // The window: another producer press lands between the decision and
        // the take. Nothing may be taken under the stale decision.
        request.request();
        assert_eq!(request.take_if_epoch(seen.epoch), None);
        let after = request.observe();
        assert_eq!(after.pending, 2);
        assert_eq!(after.epoch, seen.epoch.wrapping_add(1));
        assert!(request.is_requested());
        // A fresh observation takes.
        assert_eq!(request.take_if_epoch(after.epoch), Some(2));
        assert!(!request.is_requested());
    }

    #[test]
    fn unified_async_attention_word_covers_all_sources_and_preserves_low32_layout() {
        let word = AsyncAttentionWord::new();
        let quit = QuitPendingProtocol::new();
        let ptr = word.main_poll_word_ptr();
        let load_64 = || unsafe { AtomicU64::from_ptr(ptr.cast_mut()).load(Ordering::Acquire) };

        assert_eq!(ptr as usize % 64, 0);
        assert_eq!(word.low32_addr(), ptr as usize);
        assert_eq!(load_64(), 0);
        assert_eq!(word.load_low32(), 0);

        // High-32 RingWaiter unit is visible to Main's 64-bit poll word without
        // disturbing the legacy low-32 view.
        word.raise_ring_waiter();
        assert_eq!(word.load_low32(), 0);
        assert_eq!(load_64(), main_poll_protocol::MAIN_RING_WAITER_UNIT);

        // Low-32 QuitRequest unit, ProfilerTick, and OsSignal compose cleanly
        // with high-32 RingWaiter units.
        quit.request_n(2, &word);
        word.raise_bit(AsyncSource::ProfilerTick as u32);
        word.raise_bit(AsyncSource::OsSignal as u32);
        assert_eq!(
            word.load_low32(),
            (AsyncSource::ProfilerTick as u32)
                | (AsyncSource::OsSignal as u32)
                | (main_poll_protocol::QUIT_REQUEST_UNIT as u32)
        );
        assert_eq!(
            load_64(),
            u64::from(word.load_low32()) | main_poll_protocol::MAIN_RING_WAITER_UNIT
        );

        // consume_one leaves pending == 1, so the quit unit stays raised.
        assert!(quit.consume_one(&word));
        assert_eq!(word.raised_quit_requests(), 1);

        // Taking the last press, low-32 bits, and RingWaiter unit returns the
        // word to exactly zero.
        assert_eq!(quit.take_count(&word), 1);
        assert!(word.take_bit(AsyncSource::ProfilerTick as u32));
        assert!(word.take_bit(AsyncSource::OsSignal as u32));
        assert_eq!(word.load_low32(), 0);
        assert_eq!(load_64(), main_poll_protocol::MAIN_RING_WAITER_UNIT);
        word.clear_ring_waiter();
        assert_eq!(load_64(), 0);

        // Process-wide ASYNC_ATTENTION static layout pin: 64-byte aligned and
        // low32 addr matches 64-bit main_poll_word_ptr on little-endian.
        assert_eq!(ASYNC_ATTENTION.addr() % 64, 0);
        assert_eq!(
            ASYNC_ATTENTION.addr(),
            ASYNC_ATTENTION.main_poll_word_ptr() as usize
        );
    }
}
