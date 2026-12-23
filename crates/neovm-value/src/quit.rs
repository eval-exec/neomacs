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
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

// All shipped Neomacs targets (`x86_64` and `aarch64` on Linux/macOS/Windows)
// are 64-bit little-endian; this compile-time check guards the low32 alias.
const _: () = assert!(
    cfg!(target_has_atomic = "64") && cfg!(target_endian = "little"),
    "AsyncAttention assumes 64-bit little-endian atomics so low32_addr() aliases the low half"
);

mod sync {
    #[cfg(test)]
    pub(super) use std::sync::atomic::{AtomicBool, AtomicU32};
    pub(super) use std::sync::atomic::{AtomicU64, Ordering};
}

mod keyboard_gate;
mod main_poll_protocol;

use keyboard_gate::KeyboardQuitGate;
pub use keyboard_gate::{FrameTerminals, KeyboardQuitOwner, QuitDisposition, QuitInputSource};

use main_poll_protocol::{
    AsyncAttentionWord, LEAF_QUIT_ATTENTION_MASK, QuitPendingProtocol, count_of, drain_epoch_of,
    epoch_of, owned_pending_of, pack_pending_with_drain,
};
pub use main_poll_protocol::{
    QUIT_REQUEST_MASK, QuitClaim, QuitPollDecision, QuitPollState, TtyEscapePolicy,
    decide_pending_quit,
};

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
    /// A fatal termination signal (`SIGTERM`, `SIGHUP`, `SIGINT`) is pending
    /// (`os_signal::take_termination_signal` consumes it). Never inhibited by
    /// `inhibit-quit`, matching GNU `terminate_due_to_signal` (`src/emacs.c:453`).
    TerminationSignal = 1 << 2,
    /// Always-on QSBR/epoch reclamation requested Main to refresh its pinned
    /// epoch at its next safepoint (`PVM-ARCHITECTURE.md` r7 §5.5 R1f).
    /// Excluded from `QUIT_REQUEST_MASK` and `LEAF_QUIT_ATTENTION_MASK` so it
    /// never triggers quit or regex leaf interrupts.
    EpochAdvance = 1 << 3,
}

const _: () = {
    assert!(
        LEAF_QUIT_ATTENTION_MASK
            == QUIT_REQUEST_MASK
                | (AsyncSource::OsSignal as u32)
                | (AsyncSource::TerminationSignal as u32)
    );
    assert!((QUIT_REQUEST_MASK & (AsyncSource::EpochAdvance as u32)) == 0);
    assert!((LEAF_QUIT_ATTENTION_MASK & (AsyncSource::EpochAdvance as u32)) == 0);
};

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
///
/// Representation: one 8-byte tagged `NonNull<u8>` pointer (alignment >= 8)
/// owning one strong `Arc<QuitRequestCell>` reference plus 2 tag bits:
/// - bit 0 (`NON_MAIN_OWNER_BIT`): true only on a non-Main Green worker or
///   parallel owner.
/// - bit 1 (`IDLE_IN_READ_CHAR_BIT`): true only while Main sits inside a
///   non-Lisp idle wait in `read_char` (asserted false on Lisp entry in debug
///   builds).
/// Keeping `size_of::<QuitRequest>() == 8` and `size_of::<Option<QuitRequest>>() == 8`
/// preserves both `Context`'s pinned JIT field layout and `PT_TLS` size.
pub struct QuitRequest {
    tagged: NonNull<u8>,
}

// SAFETY: `QuitRequest` owns an `Arc<QuitRequestCell>` plus 2 low tag bits;
// `QuitRequestCell` is immutable/atomic and `Send + Sync`.
unsafe impl Send for QuitRequest {}
unsafe impl Sync for QuitRequest {}

impl Clone for QuitRequest {
    #[inline]
    fn clone(&self) -> Self {
        let ptr = self.untagged_ptr() as *const QuitRequestCell;
        // SAFETY: `self` owns a live strong `Arc<QuitRequestCell>` refcount for `ptr`.
        unsafe { Arc::increment_strong_count(ptr) };
        Self {
            tagged: self.tagged,
        }
    }
}

impl Drop for QuitRequest {
    #[inline]
    fn drop(&mut self) {
        let ptr = self.untagged_ptr() as *const QuitRequestCell;
        // SAFETY: `self` transfers its single strong `Arc<QuitRequestCell>` refcount for `ptr`.
        unsafe { Arc::decrement_strong_count(ptr) };
    }
}

impl std::fmt::Debug for QuitRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuitRequest")
            .field("cell", self.cell())
            .field("non_main_owner", &self.is_non_main_owner())
            .field("idle_in_read_char", &self.is_idle_in_read_char())
            .finish()
    }
}

/// Bit flags in [`QuitRequestCell::global_quit_flags`] (INTERIM until Step 6a).
const GLOBAL_INHIBIT_QUIT_BIT: u8 = 1 << 0;
const GLOBAL_QUIT_FLAG_BIT: u8 = 1 << 1;
const GLOBAL_THROW_ON_INPUT_BIT: u8 = 1 << 2;

/// Interim snapshot of the global (non-`let`, non-buffer-local) values of
/// `inhibit-quit`, `quit-flag`, and `throw-on-input` read with `Acquire` by
/// detached parallel owners.
///
/// **INTERIM until Step 6a (`PVM-ARCHITECTURE.md` r7 §1, A1/A2):** once Step 6a
/// makes plain symbol global values W1 word reads with `Acquire` behind the
/// tag re-check, detached owners read the global `inhibit-quit`, `quit-flag`,
/// and `throw-on-input` symbol cells directly and Step 6a deletes this mirror.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct GlobalQuitFlags {
    pub inhibit_quit: bool,
    pub quit_flag: bool,
    pub throw_on_input: bool,
}

impl GlobalQuitFlags {
    #[inline(always)]
    const fn from_bits(bits: u8) -> Self {
        Self {
            inhibit_quit: (bits & GLOBAL_INHIBIT_QUIT_BIT) != 0,
            quit_flag: (bits & GLOBAL_QUIT_FLAG_BIT) != 0,
            throw_on_input: (bits & GLOBAL_THROW_ON_INPUT_BIT) != 0,
        }
    }
}

struct QuitRequestCell {
    /// One word: `[24-bit raise_epoch | 24-bit drain_epoch | 3-bit force_quit_count (0..=4 sat) | 13-bit pending_count (0..=8191)]`
    /// packing GNU `force_quit_count` (`src/keyboard.c:12601,12715-12719`) into
    /// the same atomic CAS word as `pending_count` (`#21794` F4).
    /// The pending count is nonzero iff this cell holds one `QUIT_REQUEST_UNIT`
    /// in [`ASYNC_ATTENTION`]. `raise_epoch` moves on every raise (`request_n`),
    /// and `drain_epoch` moves atomically inside the same CAS whenever `pending`
    /// transitions to zero, eliminating any two-atomic window between `epoch`,
    /// `drain_epoch`, `force_quit_count`, and `pending` (#18052 NIT 1 / #21794 F4).
    protocol: QuitPendingProtocol,
    /// Live GNU `quit_char` (`src/keyboard.c:214,12940`) mirrored for input
    /// producers so every GUI/TTY producer intercepts the active quit
    /// character instead of hardcoded `C-g` (`7`).
    quit_char: AtomicI64,
    /// Lock-free mirror of `Control::main_owns_keyboard_quit()` (true while
    /// Main actively executes Lisp rather than sitting idle in `read_char`,
    /// blocked in a wait primitive, or yielded on the Baton).
    main_owns_keyboard_quit: AtomicBool,
    /// **INTERIM until Step 6a (`PVM-ARCHITECTURE.md` r7 §1, A1/A2):** lock-free
    /// `AtomicU8` mirror of the global (non-`let`, non-buffer-local) values of
    /// `inhibit-quit` (bit 0), `quit-flag` (bit 1), and `throw-on-input` (bit 2).
    /// Published with `Release` on every global `setq`/`set-default` and loaded
    /// with `Acquire` on detached parallel-owner polls so a global `setq` on
    /// Main is visible to detached owners without per-thread `let` bindings.
    /// Step 6a replaces this with direct W1 `Acquire` reads of the symbol global
    /// value cells and deletes this field.
    global_quit_flags: AtomicU8,
    /// `(drain_epoch, pending)` baseline captured while Main runs a Lisp
    /// callback inside `read_char` when a `ParallelActive` peer already owns
    /// preexisting `QuitRequest` press(es), so neither `maybe_quit_slow` nor
    /// `run_main_lisp_in_read_char` drains those peer presses (#18052 SF2).
    /// Stored on `QuitRequestCell` (heap-allocated) so `CommandLoop` and
    /// `Context`'s pinned ABI layout never shift.
    main_callback_peer_quit_baseline: AtomicU64,
    /// Optional scheduler wakeup hook (`#21794` F5 / `PARALLEL-IN-HOSTED-r6` §3.2)
    /// installed once by `Control::attach_quit_request` so `C-g` raises
    /// `MutatorEntry::POLL_QUIT_PENDING` on parallel owners' compiled poll words
    /// and wakes parked parallel owners (`Wait::ParallelSelect` / cancellable
    /// `Wait::HostRequest`) without waiting for timeout.
    wake_hook: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Whose typed quit character interrupts, published by the evaluator
    /// for the input producers (GNU `single_kboard`, `src/keyboard.c:3790-3812`).
    keyboard_gate: KeyboardQuitGate,
}

impl std::fmt::Debug for QuitRequestCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuitRequestCell")
            .field("protocol", &self.protocol)
            .field("quit_char", &self.quit_char)
            .field("main_owns_keyboard_quit", &self.main_owns_keyboard_quit)
            .field("global_quit_flags", &self.global_quit_flags)
            .field(
                "main_callback_peer_quit_baseline",
                &self.main_callback_peer_quit_baseline,
            )
            .field("has_wake_hook", &self.wake_hook.get().is_some())
            .field("keyboard_gate", &self.keyboard_gate)
            .finish()
    }
}

const _: () = {
    assert!(std::mem::align_of::<QuitRequestCell>() >= 8);
    assert!(std::mem::size_of::<QuitRequest>() == std::mem::size_of::<*const ()>());
    assert!(std::mem::size_of::<Option<QuitRequest>>() == std::mem::size_of::<*const ()>());
};

const NON_MAIN_OWNER_BIT: usize = 1 << 0;
const IDLE_IN_READ_CHAR_BIT: usize = 1 << 1;
const QUIT_REQUEST_TAG_MASK: usize = NON_MAIN_OWNER_BIT | IDLE_IN_READ_CHAR_BIT;

impl QuitRequest {
    #[inline(always)]
    fn untagged_ptr(&self) -> *const u8 {
        self.tagged
            .as_ptr()
            .map_addr(|addr| addr & !QUIT_REQUEST_TAG_MASK)
            .cast_const()
    }

    #[inline(always)]
    fn cell(&self) -> &QuitRequestCell {
        // SAFETY: `untagged_ptr()` is always a live `Arc<QuitRequestCell>` for `&self`.
        unsafe { &*(self.untagged_ptr() as *const QuitRequestCell) }
    }

    fn clone_cell_arc(&self) -> Arc<QuitRequestCell> {
        let ptr = self.untagged_ptr() as *const QuitRequestCell;
        // SAFETY: `self` owns a live strong `Arc<QuitRequestCell>` refcount;
        // incrementing first yields an independent `Arc<QuitRequestCell>` without
        // consuming `self`.
        unsafe {
            Arc::increment_strong_count(ptr);
            Arc::from_raw(ptr)
        }
    }

    /// A lowered request with GNU's default quit character (`C-g` = 7).
    pub fn new() -> Self {
        let raw = Arc::into_raw(Arc::new(QuitRequestCell {
            protocol: QuitPendingProtocol::new(),
            quit_char: AtomicI64::new(7),
            main_owns_keyboard_quit: AtomicBool::new(false),
            global_quit_flags: AtomicU8::new(0),
            main_callback_peer_quit_baseline: AtomicU64::new(0),
            wake_hook: OnceLock::new(),
            keyboard_gate: KeyboardQuitGate::default(),
        })) as *mut u8;
        debug_assert_eq!(raw.addr() & QUIT_REQUEST_TAG_MASK, 0);
        // SAFETY: `Arc::into_raw` always returns a non-null aligned pointer.
        Self {
            tagged: unsafe { NonNull::new_unchecked(raw) },
        }
    }

    #[inline(always)]
    fn with_tag_bit(&self, bit: usize, set: bool) -> Self {
        let cloned = self.clone();
        let raw = cloned.tagged.as_ptr();
        std::mem::forget(cloned);
        let tagged = raw.map_addr(|addr| (addr & !bit) | if set { bit } else { 0 });
        // SAFETY: `raw` is non-null with alignment >= 8, so toggling a tag bit
        // in `0..2` never yields a null address.
        Self {
            tagged: unsafe { NonNull::new_unchecked(tagged) },
        }
    }

    /// Return a handle to the same shared quit cell tagged with whether this
    /// owner is a non-Main owner (Green worker or parallel owner).
    #[doc(hidden)]
    #[inline(always)]
    pub fn with_non_main_owner(&self, non_main_owner: bool) -> Self {
        self.with_tag_bit(NON_MAIN_OWNER_BIT, non_main_owner)
    }

    /// Return a handle to the same shared quit cell tagged with whether Main
    /// is currently sitting inside a non-Lisp idle wait in `read_char`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn with_idle_in_read_char(&self, idle: bool) -> Self {
        self.with_tag_bit(IDLE_IN_READ_CHAR_BIT, idle)
    }

    /// Whether this handle belongs to a non-Main owner.
    #[doc(hidden)]
    #[inline(always)]
    pub fn is_non_main_owner(&self) -> bool {
        (self.tagged.as_ptr().addr() & NON_MAIN_OWNER_BIT) != 0
    }

    /// Whether Main is currently sitting inside a non-Lisp idle wait in
    /// `read_char`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn is_idle_in_read_char(&self) -> bool {
        (self.tagged.as_ptr().addr() & IDLE_IN_READ_CHAR_BIT) != 0
    }

    /// Return a handle to the underlying `QuitRequestCell` with all owner/view
    /// tag bits cleared (#18052 NIT 5).
    #[doc(hidden)]
    pub fn untagged_cell_clone(&self) -> Self {
        let raw = Arc::into_raw(self.clone_cell_arc()) as *mut u8;
        debug_assert_eq!(raw.addr() & QUIT_REQUEST_TAG_MASK, 0);
        // SAFETY: `Arc::into_raw` is non-null and >= 8-byte aligned.
        Self {
            tagged: unsafe { NonNull::new_unchecked(raw) },
        }
    }

    /// Current drain epoch of the shared cell (moves atomically inside
    /// `pending` whenever the pending count transitions to zero).
    #[doc(hidden)]
    #[inline(always)]
    pub fn drain_epoch(&self) -> u32 {
        drain_epoch_of(self.cell().protocol.pending.load(Ordering::Acquire))
    }

    #[inline(always)]
    fn owner_baseline(&self) -> Option<(u32, u32)> {
        if self.is_non_main_owner() {
            None
        } else {
            self.main_callback_peer_quit_baseline()
        }
    }

    /// Number of unsuspended pending `C-g` presses owned by THIS owner (#18052 r8).
    ///
    /// Single source of truth for EVERY reader (`quit_flag_value`,
    /// `project_quit_flag_read`, `quit_flag_projected_for_current_owner`,
    /// `quit_pending`, `maybe_quit_slow`): honours non-Main deferral to Main
    /// and Main's `read_char` callback peer baseline. Unwind/`let` suspensions
    /// move owned presses into `Context::quit_suspensions` so `pending` drops
    /// to zero while suspended (keeping both `maybe_quit` and `quit_pending`
    /// on the fast path).
    #[doc(hidden)]
    #[inline(always)]
    pub fn owned_pending(&self) -> u32 {
        let word = self.cell().protocol.pending.load(Ordering::Acquire);
        if count_of(word) == 0 {
            return 0;
        }
        self.owned_pending_slow(word)
    }

    #[cold]
    #[inline(never)]
    fn owned_pending_slow(&self, word: u64) -> u32 {
        if self.keyboard_quit_deferred_to_main() {
            return 0;
        }
        owned_pending_of(word, self.owner_baseline())
    }

    /// Single atomic load returning `Some((observation, owned))` iff this
    /// owner owns at least one pending press in that same word (#18052 r8).
    #[doc(hidden)]
    #[inline]
    pub fn observe_owned(&self) -> Option<(QuitObservation, u32)> {
        let word = self.cell().protocol.pending.load(Ordering::Acquire);
        if count_of(word) == 0 {
            return None;
        }
        if self.keyboard_quit_deferred_to_main() {
            return None;
        }
        let owned = owned_pending_of(word, self.owner_baseline());
        if owned == 0 {
            return None;
        }
        Some((
            QuitObservation {
                epoch: epoch_of(word),
                drain_epoch: drain_epoch_of(word),
                pending: count_of(word),
            },
            owned,
        ))
    }

    /// Lock-free read of whether Main currently owns keyboard `C-g`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn main_owns_keyboard_quit(&self) -> bool {
        self.cell().main_owns_keyboard_quit.load(Ordering::Acquire)
    }

    /// Publish Main's keyboard-quit ownership state from `Control`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn set_main_owns_keyboard_quit(&self, owns: bool) {
        self.cell()
            .main_owns_keyboard_quit
            .store(owns, Ordering::Release);
    }

    /// True when this handle belongs to a non-Main owner AND Main currently
    /// owns keyboard `C-g` (one atomic load, zero Control mutex).
    #[doc(hidden)]
    #[inline(always)]
    pub fn keyboard_quit_deferred_to_main(&self) -> bool {
        self.is_non_main_owner() && self.main_owns_keyboard_quit()
    }

    /// The active GNU `quit_char` (`0..=0o377`) observed by input producers.
    #[inline(always)]
    pub fn quit_char(&self) -> i64 {
        self.cell().quit_char.load(Ordering::Relaxed)
    }

    /// Mirror a `set-quit-char` / `set-input-mode` update to all producers.
    #[inline(always)]
    pub fn set_quit_char(&self, quit: i64) {
        self.cell().quit_char.store(quit & 0o377, Ordering::Relaxed);
    }

    /// What a producer does with a quit character typed at SOURCE: GNU's
    /// store-time check (`src/keyboard.c:3790-3812`) against the owner the
    /// evaluator last published.
    #[inline]
    pub fn quit_disposition(&self, source: QuitInputSource) -> QuitDisposition {
        self.cell().keyboard_gate.disposition(source)
    }

    /// Publish whose quit character interrupts (the evaluator, when its
    /// keyboard input lock changes), read against FRAMES, the evaluator's
    /// frame manager's frame-to-terminal table.
    pub fn publish_keyboard_quit_owner(&self, owner: KeyboardQuitOwner, frames: &FrameTerminals) {
        let gate = &self.cell().keyboard_gate;
        if let KeyboardQuitOwner::Keyboard(_) = owner {
            gate.share_frame_terminals(frames);
        }
        gate.publish(owner);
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
        self.cell().protocol.request_n(count, &ASYNC_ATTENTION.word);
        if count != 0
            && let Some(hook) = self.cell().wake_hook.get()
        {
            hook();
        }
    }

    /// Install the scheduler wakeup callback invoked after `request_n` raises
    /// at least one quit press (`#21794` F5 / `PARALLEL-IN-HOSTED-r6` §3.2).
    /// Wait-free read after one-time installation.
    #[doc(hidden)]
    pub fn set_wake_hook_once(&self, hook: Box<dyn Fn() + Send + Sync>) {
        let _ = self.cell().wake_hook.set(hook);
    }

    /// Raise the request once (the input-bridge threads, on a C-g).
    pub fn request(&self) {
        self.request_n(1);
    }

    /// Whether the request is raised, without consuming it (tests only;
    /// production code must read `owned_pending()` so deferral, baselines,
    /// and unwind suspension are always honoured, #18052 r6 F2/F3).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub fn is_requested(&self) -> bool {
        count_of(self.cell().protocol.pending.load(Ordering::Relaxed)) != 0
    }

    /// One load of the epoch and the pending count together.
    ///
    /// A reader that must decide who owns the pending presses (the idle
    /// `read_char` reader against the scheduler's runnable set) decides on
    /// this observation and then consumes with [`Self::take_owned_if_epoch`],
    /// so a press that lands after the decision is never taken under it.
    #[doc(hidden)]
    #[inline]
    pub fn observe(&self) -> QuitObservation {
        let word = self.cell().protocol.pending.load(Ordering::Acquire);
        QuitObservation {
            epoch: epoch_of(word),
            drain_epoch: drain_epoch_of(word),
            pending: count_of(word),
        }
    }

    /// Raw test-only epoch consume (production code uses
    /// [`Self::take_owned_if_epoch`], #18052 r6 F2/F3).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn take_if_epoch(&self, epoch: u32) -> Option<u32> {
        self.cell()
            .protocol
            .take_if_epoch(epoch, &ASYNC_ATTENTION.word)
    }

    /// Consume ALL presses owned by THIS owner ([`Self::owned_pending`]) ONLY
    /// if no raise happened since `epoch` was observed (single atomic CAS,
    /// honouring non-Main deferral and Main's callback baseline, #18052 r6 F2a / r8).
    #[doc(hidden)]
    #[inline]
    pub fn take_owned_if_epoch(&self, epoch: u32) -> Option<u32> {
        if self.keyboard_quit_deferred_to_main() {
            return Some(0);
        }
        self.cell().protocol.take_owned_if_epoch(
            epoch,
            self.owner_baseline(),
            &ASYNC_ATTENTION.word,
        )
    }

    /// Raw test-only bounded consume (production code uses `take_owned_pending`,
    /// #18052 r6 F2/F3).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn consume_n(&self, limit: u32) -> u32 {
        self.cell().protocol.consume_n(limit, &ASYNC_ATTENTION.word)
    }

    /// Raw test-only drain-epoch consume (#18052 r7 R5).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn consume_n_if_drain_epoch(&self, limit: u32, expected_drain_epoch: u32) -> u32 {
        self.cell().protocol.consume_n_if_drain_epoch(
            limit,
            expected_drain_epoch,
            &ASYNC_ATTENTION.word,
        )
    }

    /// Raw test-only single-press consume (production code uses
    /// [`Self::consume_one_owned`], #18052 r6 F2/F3).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn consume_one(&self) -> bool {
        self.cell().protocol.consume_one(&ASYNC_ATTENTION.word)
    }

    /// Consume ALL pending presses owned by THIS owner ([`Self::owned_pending`])
    /// in ONE atomic CAS on `pending` (#18052 r5 / r8). Honours non-Main deferral
    /// to Main and Main's `read_char` callback peer baseline, so it never takes
    /// a `ParallelActive` peer's press.
    #[doc(hidden)]
    #[inline(always)]
    pub fn take_owned_pending(&self) -> u32 {
        if count_of(self.cell().protocol.pending.load(Ordering::Acquire)) == 0 {
            return 0;
        }
        self.take_owned_pending_slow()
    }

    #[cold]
    #[inline(never)]
    fn take_owned_pending_slow(&self) -> u32 {
        if self.keyboard_quit_deferred_to_main() {
            return 0;
        }
        self.cell()
            .protocol
            .take_owned(self.owner_baseline(), &ASYNC_ATTENTION.word)
    }

    /// Consume at most one pending press strictly within [`Self::owned_pending`]
    /// (for controlling-TTY 2nd-`C-g` emergency escape under `inhibit-quit`,
    /// spending the escape press without ever touching a peer's baseline press).
    #[doc(hidden)]
    #[inline(always)]
    pub fn consume_one_owned(&self) -> bool {
        if count_of(self.cell().protocol.pending.load(Ordering::Acquire)) == 0 {
            return false;
        }
        self.consume_one_owned_slow()
    }

    #[cold]
    #[inline(never)]
    fn consume_one_owned_slow(&self) -> bool {
        if self.keyboard_quit_deferred_to_main() {
            return false;
        }
        self.cell()
            .protocol
            .take_owned_up_to(1, self.owner_baseline(), &ASYNC_ATTENTION.word)
            != 0
    }

    /// Single canonical owned overwrite rule (#18052 r6 F2/F4): consume ALL
    /// presses owned by THIS owner (`take_owned_pending`) and account for
    /// EVERY consumed press in `force_quit_count` using GNU's press-time rule
    /// (`keyboard.c:12715-12719`) regardless of whether the new value is nil
    /// or non-nil. Returns the number of owned presses consumed.
    #[doc(hidden)]
    #[inline(always)]
    pub fn overwrite_owned(&self, raw_was_nil: bool) -> u32 {
        let consumed = self.take_owned_pending();
        if consumed != 0 {
            self.advance_force_quit_for_presses(raw_was_nil, consumed);
        }
        consumed
    }

    /// Single-claimant atomic consumption of owned pending `C-g` presses
    /// (`PVM-ARCHITECTURE` r7 §2.3 B2 + `PARALLEL-IN-HOSTED` r6.1 A5).
    ///
    /// Non-blocking guarantee: implemented as a lock-free CAS loop on the
    /// protocol word — no lock, no poll, no allocation. Safe to call from
    /// Main's park and stop-acknowledgement paths (G6/F6) and from `nmjit`
    /// poll slow paths (B5).
    ///
    /// Honors [`Self::keyboard_quit_deferred_to_main`] (so non-Main owners
    /// never claim presses owned by Main) and [`Self::owner_baseline`].
    /// Strictly ONE claimant across Main and every owner wins any burst
    /// (`QuitClaim::Normal` or `QuitClaim::ForceQuit`); racing losers observe
    /// `QuitClaim::None`.
    #[inline]
    pub fn try_claim_quit(&self, poll: QuitPollState, tty_escape: TtyEscapePolicy) -> QuitClaim {
        if count_of(self.cell().protocol.pending.load(Ordering::Acquire)) == 0 {
            return QuitClaim::None;
        }
        self.try_claim_quit_slow(poll, tty_escape)
    }

    #[cold]
    #[inline(never)]
    fn try_claim_quit_slow(&self, poll: QuitPollState, tty_escape: TtyEscapePolicy) -> QuitClaim {
        if self.keyboard_quit_deferred_to_main() {
            return QuitClaim::None;
        }
        self.cell().protocol.try_claim_quit(
            poll,
            tty_escape,
            self.owner_baseline(),
            &ASYNC_ATTENTION.word,
        )
    }

    /// Publish one bit of the interim `global_quit_flags` mirror (`Release`).
    ///
    /// INTERIM until Step 6a (`PVM-ARCHITECTURE.md` r7 §1, A1/A2); deleted once
    /// detached owners read plain symbol global value cells directly with `Acquire`.
    #[inline(always)]
    fn publish_global_quit_flag_bit(&self, bit: u8, non_nil: bool) -> bool {
        let cur = self.cell().global_quit_flags.load(Ordering::Relaxed);
        let was_set = (cur & bit) != 0;
        if was_set == non_nil {
            return was_set;
        }
        let prev = if non_nil {
            self.cell()
                .global_quit_flags
                .fetch_or(bit, Ordering::Release)
        } else {
            self.cell()
                .global_quit_flags
                .fetch_and(!bit, Ordering::Release)
        };
        (prev & bit) != 0
    }

    /// Publish the global `inhibit-quit` state (`Release`, interim until Step 6a).
    /// When global `inhibit-quit` transitions `true -> false` while quit presses
    /// are pending, invoke the scheduler wake hook so compiled `nmjit` loops on
    /// parallel owners re-check `try_claim_quit` (`#21794` F5).
    ///
    /// **Lock-order invariant (`#21864` item 4):** callers MUST NOT store to
    /// global `inhibit-quit` (or call this method) while holding `Control.state`,
    /// because the installed wake hook acquires `Control.state` to raise
    /// `POLL_QUIT_PENDING` on registered parallel owners.
    #[doc(hidden)]
    #[inline(always)]
    pub fn publish_global_inhibit_quit(&self, non_nil: bool) {
        let was_set = self.publish_global_quit_flag_bit(GLOBAL_INHIBIT_QUIT_BIT, non_nil);
        if was_set
            && !non_nil
            && count_of(self.cell().protocol.pending.load(Ordering::Acquire)) != 0
            && let Some(hook) = self.cell().wake_hook.get()
        {
            hook();
        }
    }

    /// Publish the global `quit-flag` state (`Release`, interim until Step 6a).
    #[doc(hidden)]
    #[inline(always)]
    pub fn publish_global_quit_flag(&self, non_nil: bool) {
        self.publish_global_quit_flag_bit(GLOBAL_QUIT_FLAG_BIT, non_nil);
    }

    /// Publish the global `throw-on-input` state (`Release`, interim until Step 6a).
    #[doc(hidden)]
    #[inline(always)]
    pub fn publish_global_throw_on_input(&self, non_nil: bool) {
        self.publish_global_quit_flag_bit(GLOBAL_THROW_ON_INPUT_BIT, non_nil);
    }

    /// Publish all three global quit-flag bits using per-bit RMWs (`Release`,
    /// interim until Step 6a, `#21794` review).
    #[doc(hidden)]
    #[inline(always)]
    pub fn publish_global_quit_flags(&self, flags: GlobalQuitFlags) {
        self.publish_global_inhibit_quit(flags.inhibit_quit);
        self.publish_global_quit_flag(flags.quit_flag);
        self.publish_global_throw_on_input(flags.throw_on_input);
    }

    /// Load the global quit-flag bits (`Acquire`, interim until Step 6a).
    #[doc(hidden)]
    #[inline(always)]
    pub fn load_global_quit_flags(&self) -> GlobalQuitFlags {
        GlobalQuitFlags::from_bits(self.cell().global_quit_flags.load(Ordering::Acquire))
    }

    /// True if global `quit-flag` or `throw-on-input` is currently non-nil
    /// (`Acquire`, interim until Step 6a).
    #[doc(hidden)]
    #[inline(always)]
    pub fn has_global_quit_or_throw_flag(&self) -> bool {
        (self.cell().global_quit_flags.load(Ordering::Acquire)
            & (GLOBAL_QUIT_FLAG_BIT | GLOBAL_THROW_ON_INPUT_BIT))
            != 0
    }

    /// Current GNU `force_quit_count` value (`src/keyboard.c:12601`).
    #[doc(hidden)]
    #[inline]
    pub fn force_quit_count(&self) -> u32 {
        self.cell().protocol.force_quit_count()
    }

    /// Current GNU `force_quit_count` value for tests.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn force_quit_count_for_test(&self) -> u32 {
        self.force_quit_count()
    }

    /// Raw test-only full drain (production code uses `take_owned_pending`,
    /// #18052 r6 F2/F3).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn take_count(&self) -> u32 {
        self.cell().protocol.take_count(&ASYNC_ATTENTION.word)
    }

    /// Raw test-only full drain returning bool (production code uses
    /// `take_owned_pending`, #18052 r6 F2/F3).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn take(&self) -> bool {
        self.take_count() != 0
    }

    /// Advance GNU's `force_quit_count` (`src/keyboard.c:12715-12719`) at press
    /// time for `presses` quit-character interrupts arriving when raw
    /// `Vquit_flag` was `raw_quit_flag_was_nil` via ONE atomic `fetch_update`
    /// RMW (zero load-then-store race, #18052 r6 F4):
    /// press 1 computes `raw_quit_flag_was_nil ? 1 : force_quit_count + 1`, and
    /// each additional press in the burst increments by 1. Nothing resets
    /// `force_quit_count` on `quit-flag = nil`, matching GNU.
    #[doc(hidden)]
    #[inline]
    pub fn advance_force_quit_for_presses(&self, raw_quit_flag_was_nil: bool, presses: u32) -> u32 {
        self.cell()
            .protocol
            .advance_force_quit_for_presses(raw_quit_flag_was_nil, presses)
    }

    /// Advance GNU's `force_quit_count` (`src/keyboard.c:12715-12716`) for one
    /// quit-character interrupt on the evaluator thread and return the new
    /// count.
    #[doc(hidden)]
    #[inline]
    pub fn record_force_quit_press(&self, quit_flag_is_nil: bool) -> u32 {
        self.advance_force_quit_for_presses(quit_flag_is_nil, 1)
    }

    /// Read Main's active `(drain_epoch, pending)` peer-quit baseline while
    /// Main is inside a `read_char` Lisp callback (#18052 SF2).
    #[doc(hidden)]
    #[inline(always)]
    pub fn main_callback_peer_quit_baseline(&self) -> Option<(u32, u32)> {
        let word = self
            .cell()
            .main_callback_peer_quit_baseline
            .load(Ordering::Relaxed);
        if word & MAIN_CALLBACK_BASELINE_PRESENT == 0 {
            None
        } else {
            Some((drain_epoch_of(word), count_of(word)))
        }
    }

    /// Set or clear Main's `(drain_epoch, pending)` peer-quit baseline while
    /// Main is inside a `read_char` Lisp callback (#18052 SF2).
    #[doc(hidden)]
    #[inline(always)]
    pub fn set_main_callback_peer_quit_baseline(&self, baseline: Option<(u32, u32)>) {
        let word = match baseline {
            None => 0,
            Some((drain_epoch, pending)) => {
                MAIN_CALLBACK_BASELINE_PRESENT | pack_pending_with_drain(0, drain_epoch, pending)
            }
        };
        self.cell()
            .main_callback_peer_quit_baseline
            .store(word, Ordering::Relaxed);
    }

    /// Lower the request and reset `force_quit_count` (test harnesses only,
    /// #18052 r6 F2/F3).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn clear(&self) {
        let _ = self.take_count();
        self.cell().protocol.clear_force_quit_count();
    }
}

/// One observation of a [`QuitRequest`]: the raise epoch, drain epoch, and
/// pending count, read together from one atomic word (#18052 NIT 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuitObservation {
    /// Moves on every raise (24-bit wrapping). Equal epochs mean no press landed in between.
    pub epoch: u32,
    /// Moves on every drain-to-zero (24-bit wrapping).
    pub drain_epoch: u32,
    /// Unread presses at the observation (13-bit, saturates at `MAX_PENDING_COUNT` = 8191).
    pub pending: u32,
}

const MAIN_CALLBACK_BASELINE_PRESENT: u64 = 1 << 63;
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

/// Process-wide wait-free hook installed by `neovm-eval` computing the active
/// `Context`'s live `(inhibit_quit, raw_quit_flag_non_nil)` directly from
/// `Obarray` + `BufferStorage` + `OwnerSlab` at decision time (zero caching,
/// cold slow path only when `owned_pending != 0`, #18052 r9 Item 1).
static LIVE_QUIT_POLL_STATE_HOOK: std::sync::OnceLock<fn() -> Option<QuitPollState>> =
    std::sync::OnceLock::new();

/// Install the process-wide live quit-poll state reader used by
/// [`poll_quit_for_leaf`]'s cold slow path.
#[doc(hidden)]
pub fn install_live_quit_poll_state_hook(hook: fn() -> Option<QuitPollState>) {
    let _ = LIVE_QUIT_POLL_STATE_HOOK.set(hook);
}

/// Live OS-signal classification inputs read without allocation from the
/// active Lisp carrier (`Obarray` + `BufferStorage` + `OwnerSlab` + shutdown
/// latch) when a pure-Rust leaf takes its cold signal-poll path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct LeafOsSignalContext<'a> {
    /// Printed name of `debug-on-event` when it holds a symbol, matching GNU
    /// `handle_user_signal` (`src/keyboard.c:8492-8493`).
    pub debug_on_event_name: Option<&'a str>,
    /// Whether `throw-on-input` is currently non-nil.
    pub throw_on_input_non_nil: bool,
    /// Whether `Context::shutdown_request` has already been published (so
    /// `maybe_quit()` would ignore any further `TerminationSignal`).
    pub shutdown_requested: bool,
}

/// Outcome of polling a pending non-fatal `OsSignal` or `TerminationSignal`
/// inside a pure-Rust leaf (`regex`, `dfa`, `short_literal`, `suffix_literal`,
/// `ccl`).
///
/// Mirrors GNU `probably_quit -> process_pending_signals`: benign user signals
/// (`SIGUSR1`, or `SIGUSR2` when `debug-on-event` does not name it and
/// `throw-on-input` is nil) clear `AsyncSource::OsSignal` in place while
/// leaving the delivery queued in `PENDING[sig]` for `read_char`, so a burst
/// of benign signals never aborts or livelocks a long match. Stale or already-
/// ignored `TerminationSignal` bits (when `TERMINATION_SIGNAL <= 0` or
/// `shutdown_requested`) are likewise cleared in place so non-retryable leaves
/// never return a bogus no-match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum LeafOsSignalPoll {
    /// Benign user signal, stale/ignored termination bit, or already drained;
    /// the leaf may continue without restarting.
    Continue,
    /// An actionable fatal termination signal (`SIGTERM`/`SIGHUP`/`SIGINT`)
    /// was observed (`TERMINATION_SIGNAL > 0` and `!shutdown_requested`);
    /// abort the leaf unconditionally so `maybe_quit()` runs `kill-emacs`.
    AbortForQuit,
    /// A handled OS signal needs Lisp-side action (`debug-on-event` debugger
    /// arm or `throw-on-input` wakeup); retryable leaves unwind to
    /// `maybe_quit()?` while `AsyncSource::OsSignal` remains raised, and
    /// non-retryable leaves latch past it for the remainder of the match.
    AbortForPendingSignal,
}

/// Process-wide hook installed by `neovm-eval`/`neovm-core` classifying
/// pending `AsyncSource::TerminationSignal` / `AsyncSource::OsSignal` in place
/// for pure-Rust leaves.
static LIVE_OS_SIGNAL_POLL_HOOK: std::sync::OnceLock<fn() -> LeafOsSignalPoll> =
    std::sync::OnceLock::new();

/// Install the process-wide in-place OS-signal classifier used by
/// [`poll_quit_for_leaf`] and [`RegexQuitControl`]'s cold slow path.
#[doc(hidden)]
pub fn install_live_os_signal_poll_hook(hook: fn() -> LeafOsSignalPoll) {
    let _ = LIVE_OS_SIGNAL_POLL_HOOK.set(hook);
}

/// Classify a raised [`AsyncSource::TerminationSignal`] bit in place for a
/// pure-Rust leaf. Standalone lower-crate unit tests that never register the
/// hook fall back to [`LeafOsSignalPoll::AbortForQuit`].
#[doc(hidden)]
#[cold]
#[inline(never)]
pub fn poll_termination_for_leaf() -> LeafOsSignalPoll {
    match LIVE_OS_SIGNAL_POLL_HOOK.get() {
        Some(hook) => hook(),
        None => LeafOsSignalPoll::AbortForQuit,
    }
}

/// Classify a raised [`AsyncSource::OsSignal`] bit in place for a pure-Rust
/// leaf. Standalone lower-crate unit tests that never register the hook fall
/// back to [`LeafOsSignalPoll::AbortForPendingSignal`].
#[doc(hidden)]
#[cold]
#[inline(never)]
pub fn poll_os_signal_for_leaf() -> LeafOsSignalPoll {
    match LIVE_OS_SIGNAL_POLL_HOOK.get() {
        Some(hook) => hook(),
        None => LeafOsSignalPoll::AbortForPendingSignal,
    }
}

/// Process-wide wait-free hook installed by `neovm-eval`/`neovm-core` reporting
/// whether an active controlling TTY currently handles 2nd-`C-g` emergency
/// escape (`has_controlling_tty_emergency_escape`, #18052 r8 R4).
static CONTROLLING_TTY_ESCAPE_HOOK: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

/// Install the process-wide controlling-TTY emergency-escape predicate used by
/// [`poll_quit_for_leaf`]'s cold slow path (wait-free, zero per-call guard
/// overhead, zero `unsafe`).
#[doc(hidden)]
pub fn install_controlling_tty_escape_hook(hook: fn() -> bool) {
    let _ = CONTROLLING_TTY_ESCAPE_HOOK.set(hook);
}

#[inline]
fn has_controlling_tty_escape_live() -> bool {
    CONTROLLING_TTY_ESCAPE_HOOK.get().is_some_and(|hook| hook())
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

/// Outcome of polling pending quit inside a pure-Rust leaf (`regex` / `ccl`)
/// without any TLS retry latch (#18052 r9 Item 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum LeafQuitPoll {
    /// Continue execution (`owned_pending == 0` and no OS/termination signal
    /// pending, or `inhibit-quit` is non-nil below both the controlling-TTY
    /// 2nd-`C-g` escape and non-TTY 3rd-`C-g` force-quit threshold).
    Continue,
    /// Abort the leaf so the caller's `maybe_quit()` drains and signals `quit`
    /// or runs `kill-emacs` for a fatal termination signal (`SIGTERM`/`SIGHUP`/`SIGINT`).
    AbortForQuit,
    /// Controlling-TTY 2nd-`C-g` emergency escape (`keyboard.c:12650ff`):
    /// non-retryable leaves (`quit_pending()`) treat this as `false` (continue),
    /// while retryable matcher leaves (`RegexQuitControl::retryable_tty_escape`)
    /// unwind to `maybe_quit()?` and restart if the user continues.
    AbortForTtyEmergencyEscape,
    /// A non-fatal handled OS signal (`SIGUSR1`/`SIGUSR2`) is pending:
    /// non-retryable leaves (`quit_pending()`) treat this as `false` (continue),
    /// while retryable matcher leaves unwind to `maybe_quit()?` so
    /// `debug-on-event` / `throw-on-input` fire promptly and benign signals
    /// drain and restart the search cleanly.
    AbortForPendingSignal,
}

/// Low-half mask covering raised `QuitRequest` counter bits (`8..32`),
/// re-exported for pure-Rust leaves that inspect [`leaf_quit_attention_bits`].
#[doc(hidden)]
pub const LEAF_QUIT_REQUEST_MASK: u32 = QUIT_REQUEST_MASK;

/// Single-load global fast path: true only when at least one `QuitRequest`
/// in this process currently holds a `QUIT_REQUEST_UNIT` in
/// [`ASYNC_ATTENTION`] (bits `8..32`).
///
/// Mirrors GNU's `QUIT` macro (`src/lisp.h:3897-3901`): one relaxed global
/// load, zero TLS lookup and zero `RefCell` borrow when no `C-g` is pending.
/// Immune to `ProfilerTick` (bit 0), `OsSignal` (bit 1), `TerminationSignal`
/// (bit 2), and open-era `RingWaiter` units (bits `32..64`).
#[doc(hidden)]
#[inline(always)]
pub fn any_quit_request_raised() -> bool {
    (ASYNC_ATTENTION.load() & QUIT_REQUEST_MASK) != 0
}

/// Single-load global fast path for pure-Rust leaf safe points (`regex`,
/// `dfa`, `ccl`): returns the non-zero subset of [`LEAF_QUIT_ATTENTION_MASK`]
/// (`QuitRequest` units, `OsSignal`, `TerminationSignal`) in ONE relaxed load
/// of [`ASYNC_ATTENTION`], immune to `ProfilerTick` and `RingWaiter`.
#[doc(hidden)]
#[inline(always)]
pub fn leaf_quit_attention_bits() -> u32 {
    ASYNC_ATTENTION.load() & LEAF_QUIT_ATTENTION_MASK
}

/// Boolean single-load global fast path for pure-Rust leaf safe points:
/// returns `true` iff any `QuitRequest`, `OsSignal`, or `TerminationSignal`
/// attention bit is raised. Unlike returning `bits` into the caller, a bool
/// lets LLVM emit a 3-instruction fall-through (`mov; test $mask, %eax; jne`)
/// without keeping a masked value live in a second register across hot loops.
#[doc(hidden)]
#[inline(always)]
pub fn any_leaf_quit_attention_raised() -> bool {
    (ASYNC_ATTENTION.load() & LEAF_QUIT_ATTENTION_MASK) != 0
}

/// Poll GNU `maybe_quit()`'s live decision for a pure-Rust leaf without needing
/// `&mut Context` (#18052 r9 Items 1+3, #20153).
///
/// Fast path: ONE relaxed load of [`ASYNC_ATTENTION`] masked by
/// [`LEAF_QUIT_ATTENTION_MASK`] (`0` -> `Continue` with zero TLS/RefCell
/// overhead).
/// Cold slow path:
/// - `TerminationSignal` -> delegates to `poll_termination_for_leaf()`.
/// - `QuitRequest` -> checks this thread's `owned_pending()` and the live
///   `(inhibit-quit, raw quit-flag)` hook.
/// - `OsSignal` -> delegates to `poll_os_signal_for_leaf()`.
#[doc(hidden)]
#[inline(always)]
pub fn poll_quit_for_leaf() -> LeafQuitPoll {
    if !any_leaf_quit_attention_raised() {
        return LeafQuitPoll::Continue;
    }
    poll_quit_for_leaf_cold()
}

#[cold]
#[inline(never)]
fn poll_quit_for_leaf_cold() -> LeafQuitPoll {
    let bits = leaf_quit_attention_bits();
    if bits == 0 {
        return LeafQuitPoll::Continue;
    }
    let mut os_signal_checked = false;
    if (bits & (AsyncSource::TerminationSignal as u32)) != 0 {
        os_signal_checked = true;
        match poll_termination_for_leaf() {
            LeafOsSignalPoll::AbortForQuit => return LeafQuitPoll::AbortForQuit,
            LeafOsSignalPoll::AbortForPendingSignal => return LeafQuitPoll::AbortForPendingSignal,
            LeafOsSignalPoll::Continue => {}
        }
    }
    if (bits & QUIT_REQUEST_MASK) != 0 {
        let poll = poll_quit_for_leaf_from_tls();
        if !matches!(poll, LeafQuitPoll::Continue) {
            return poll;
        }
    }
    if !os_signal_checked && (bits & (AsyncSource::OsSignal as u32)) != 0 {
        return match poll_os_signal_for_leaf() {
            LeafOsSignalPoll::Continue => LeafQuitPoll::Continue,
            LeafOsSignalPoll::AbortForQuit => LeafQuitPoll::AbortForQuit,
            LeafOsSignalPoll::AbortForPendingSignal => LeafQuitPoll::AbortForPendingSignal,
        };
    }
    LeafQuitPoll::Continue
}

#[cold]
#[inline(never)]
fn poll_quit_for_leaf_from_tls() -> LeafQuitPoll {
    QUIT_REQUESTED_TLS.with(|cell| {
        let borrow = cell.borrow();
        let Some(req) = borrow.as_ref() else {
            return LeafQuitPoll::Continue;
        };
        let pending = req.owned_pending();
        if pending == 0 {
            return LeafQuitPoll::Continue;
        }
        poll_quit_for_leaf_slow(req, pending)
    })
}

#[cold]
#[inline(never)]
fn poll_quit_for_leaf_slow(req: &QuitRequest, effective_pending: u32) -> LeafQuitPoll {
    let Some(hook) = LIVE_QUIT_POLL_STATE_HOOK.get() else {
        // Standalone lower-crate unit tests (`neovm-value`, `neovm-text`) do
        // not link `neovm-eval` and never register the live hook; in those
        // tests `QUIT_REQUESTED_TLS` is the sole quit indicator.
        return LeafQuitPoll::AbortForQuit;
    };
    // When `neovm-eval` registered the hook but no live view is installed on
    // this thread (e.g. carrier TLS parked or retracted), fail toward
    // `Continue` instead of ignoring `inhibit-quit`; `maybe_quit()` decides on
    // resume (#18052 r10 Item 3).
    let Some(state) = hook() else {
        return LeafQuitPoll::Continue;
    };
    match decide_pending_quit(
        effective_pending,
        state,
        req.force_quit_count(),
        TtyEscapePolicy::from_bool(has_controlling_tty_escape_live()),
    ) {
        QuitPollDecision::Continue => LeafQuitPoll::Continue,
        QuitPollDecision::DrainAndSignal => LeafQuitPoll::AbortForQuit,
        QuitPollDecision::ControllingTtyEmergencyEscape => LeafQuitPoll::AbortForTtyEmergencyEscape,
    }
}

/// Check whether GNU `maybe_quit()` would abort a non-retryable leaf right now
/// without needing `&mut Context` (#18052 r9 Items 1+3).
///
/// Returns `true` ONLY for [`LeafQuitPoll::AbortForQuit`]; controlling-TTY
/// 2nd-`C-g` emergency escape returns `false` here so non-retryable leaves
/// (CCL, font, fontset, treesit) never falsely abort on 2nd `C-g`.
#[inline]
pub fn quit_pending() -> bool {
    matches!(poll_quit_for_leaf(), LeafQuitPoll::AbortForQuit)
}

/// Fast-path atomic read of this owner's pending `C-g` count for a pure-Rust
/// leaf that runs zero Lisp (`RegexQuitControl::poll_abort`).
///
/// Guarded by [`any_quit_request_raised`] (one relaxed load of
/// [`ASYNC_ATTENTION`] bits `8..32`), so when no `C-g` is pending in the
/// process it returns `0` without touching `QUIT_REQUESTED_TLS` or `RefCell`
/// (#20153). Inside one pure-Rust matcher call, `(inhibit-quit, raw quit-flag)`
/// cannot change; only `owned_pending` can advance asynchronously when a new
/// `C-g` lands from the input bridge. Remembering the last `Continue` count on
/// the stack-scoped `RegexQuitControl` keeps backtracking under
/// `inhibit-quit = t` with 1 pending `C-g` off the live hook while still
/// invoking it once per call and on every newly arrived `C-g`.
#[doc(hidden)]
#[inline(always)]
pub fn owned_pending_for_leaf() -> u32 {
    if !any_quit_request_raised() {
        return 0;
    }
    owned_pending_for_leaf_slow()
}

#[cold]
#[inline(never)]
fn owned_pending_for_leaf_slow() -> u32 {
    QUIT_REQUESTED_TLS.with(|cell| cell.borrow().as_ref().map_or(0, QuitRequest::owned_pending))
}

/// Used by `quit-flag`'s forwarding descriptor (`LispObjFwd::get` and
/// `ThreadProjectionDescriptor::project_quit_flag_read`): returns `true` iff
/// the active owner owns at least one pending `C-g` press (`owned_pending != 0`).
#[inline(always)]
pub(crate) fn quit_flag_projected_for_current_owner() -> bool {
    if !any_quit_request_raised() {
        return false;
    }
    quit_flag_projected_for_current_owner_slow()
}

#[cold]
#[inline(never)]
fn quit_flag_projected_for_current_owner_slow() -> bool {
    QUIT_REQUESTED_TLS
        .try_with(|cell| {
            cell.borrow()
                .as_ref()
                .is_some_and(|req| req.owned_pending() != 0)
        })
        .unwrap_or(false)
}

/// Used by `quit-flag`'s forwarding descriptor (`LispObjFwd::set` and
/// `ThreadProjectionDescriptor::consume_quit_flag_write`): delegates directly to
/// [`QuitRequest::overwrite_owned`] (one rule, one place, #18052 r6 F2/F4).
#[inline]
pub(crate) fn consume_quit_request_on_quit_flag_write(raw_was_nil: bool) {
    let _ = QUIT_REQUESTED_TLS.try_with(|cell| {
        if let Some(req) = cell.borrow().as_ref() {
            let _ = req.overwrite_owned(raw_was_nil);
        }
    });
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
                drain_epoch: again.drain_epoch.wrapping_add(1),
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

    #[test]
    fn ring_waiter_unit_keeps_leaf_quit_fast_path_off_cold_tls() {
        struct AttentionCleanupGuard;
        impl Drop for AttentionCleanupGuard {
            fn drop(&mut self) {
                ASYNC_ATTENTION.clear_ring_waiter();
                let _ = ASYNC_ATTENTION.take(AsyncSource::ProfilerTick);
                let _ = ASYNC_ATTENTION.take(AsyncSource::OsSignal);
                let _ = ASYNC_ATTENTION.take(AsyncSource::TerminationSignal);
            }
        }

        ASYNC_ATTENTION.raise_ring_waiter();
        ASYNC_ATTENTION.raise(AsyncSource::ProfilerTick);
        let _guard = AttentionCleanupGuard;

        assert!(ASYNC_ATTENTION.load_main_poll() >= main_poll_protocol::MAIN_RING_WAITER_UNIT);
        assert_eq!(
            ASYNC_ATTENTION.load() & !QUIT_REQUEST_MASK,
            AsyncSource::ProfilerTick as u32
        );
        assert!(!any_quit_request_raised());

        // Hold an active mutable borrow on `QUIT_REQUESTED_TLS` so any cold
        // fallback into `QUIT_REQUESTED_TLS.with(|c| c.borrow())` panics.
        QUIT_REQUESTED_TLS.with(|cell| {
            let _mut_borrow = cell.borrow_mut();
            assert!(!any_quit_request_raised());
            assert_eq!(poll_quit_for_leaf(), LeafQuitPoll::Continue);
            assert_eq!(owned_pending_for_leaf(), 0);
            assert!(!quit_flag_projected_for_current_owner());

            // Non-fatal OsSignal (SIGUSR1/SIGUSR2) must stay off cold TLS and
            // surface `AbortForPendingSignal` for retryable leaves while
            // keeping non-retryable `quit_pending()` false.
            ASYNC_ATTENTION.raise(AsyncSource::OsSignal);
            assert!(!any_quit_request_raised());
            assert_eq!(poll_quit_for_leaf(), LeafQuitPoll::AbortForPendingSignal);
            assert!(!quit_pending());

            // Fatal TerminationSignal (SIGTERM/SIGHUP/SIGINT) must stay off
            // cold TLS and abort every leaf unconditionally.
            ASYNC_ATTENTION.raise(AsyncSource::TerminationSignal);
            assert!(!any_quit_request_raised());
            assert_eq!(poll_quit_for_leaf(), LeafQuitPoll::AbortForQuit);
            assert!(quit_pending());

            let _ = ASYNC_ATTENTION.take(AsyncSource::TerminationSignal);
            let _ = ASYNC_ATTENTION.take(AsyncSource::OsSignal);
            assert_eq!(poll_quit_for_leaf(), LeafQuitPoll::Continue);
        });

        // Raising an actual QuitRequest flips the masked fast path to true.
        let req = QuitRequest::new();
        req.request();
        assert!(any_quit_request_raised());
        assert_eq!(req.take_count(), 1);
        assert!(!any_quit_request_raised());
    }
}
