//! Unified 64-bit asynchronous attention word and Main quit-request protocol.
//!
//! This single production module is compiled into `neovm-value` with `std::sync`
//! AND included directly into `crates/neovm-core/tests/nmjit-publication-loom`
//! with `loom::sync` so Loom verifies the exact production protocol rather than
//! a hand-copied model.
//!
//! Bit layout of [`AsyncAttentionWord`] (little-endian `AtomicU64`):
//! - Bits `0..32` (low 32 bits, identical to the legacy `u32` `ASYNC_ATTENTION`
//!   word read by `Context::attention_clear` and legacy JIT `uload32`):
//!   - Bit `0` (`1 << 0`): `ProfilerTick`
//!   - Bit `1` (`1 << 1`): `OsSignal` (handled OS signals such as `SIGUSR1`/`SIGUSR2`
//!     and fatal termination signals)
//!   - Bit `2` (`1 << 2`): `TerminationSignal` (fatal termination signals
//!     `SIGTERM`/`SIGHUP`/`SIGINT` -> `kill-emacs`, never inhibited by `inhibit-quit`)
//!   - Bit `3` (`1 << 3`): `EpochAdvance` (always-on QSBR/epoch reclamation
//!     poll nudge for Main; excluded from `QUIT_REQUEST_MASK` and
//!     `LEAF_QUIT_ATTENTION_MASK`)
//!   - Bits `8..32` (`QUIT_REQUEST_UNIT = 1 << 8`): count of raised
//!     `QuitRequest` cells in this process
//! - Bits `32..64` (high 32 bits, Main open-era parallel coordination):
//!   - Bits `32..64` (`MAIN_RING_WAITER_UNIT = 1 << 32`): count of raised
//!     open-era `RingWaiter`s (parallel owner waiting for Main's serial ticket,
//!     or era closing).
//!
//! Because all bit-0/1 RMWs (`fetch_or`/`fetch_and`) are disjoint from the
//! additive counters at bit 8 and bit 32, and `fetch_add`/`fetch_sub` of
//! `1 << 8` and `1 << 32` commute modulo `2^64`, every producer is 100%
//! lock-free and async-signal-safe (single `lock or` / `lock xadd`), and
//! Main's compiled `nmjit` loop observes EVERY async source (`C-g`, triple-`C-g`,
//! profiler tick, handled OS signal, `SIGTERM`, and open-era `RingWaiter`) with
//! ONE 64-bit load (`poll_word_ptr`).

// Compiled against both `std::sync::atomic` and `loom::sync::atomic` (which
// does not yet provide `try_update`, so `fetch_update` remains required here).
#![allow(deprecated)]

#[cfg(test)]
use super::sync::{AtomicBool, AtomicU32};
use super::sync::{AtomicU64, Ordering};

/// Low-half counter unit for raised `QuitRequest` cells (bits `8..32`).
pub const QUIT_REQUEST_UNIT: u64 = 1 << 8;

/// High-half counter unit for raised open-era `RingWaiter`s (bits `32..64`).
pub const MAIN_RING_WAITER_UNIT: u64 = 1 << 32;

/// Low-half mask covering the legacy 32-bit `ASYNC_ATTENTION` view.
pub const LOW32_MASK: u64 = 0xFFFF_FFFF;

/// Low-half mask covering raised `QuitRequest` counter bits (`8..32`),
/// excluding `ProfilerTick` (bit 0), `OsSignal` (bit 1), `TerminationSignal`
/// (bit 2), and high-half open-era `RingWaiter` units (bits `32..64`, stripped
/// by `load_low32`).
pub const QUIT_REQUEST_MASK: u32 = 0xFFFF_FF00;

/// Low-half mask polled by pure-Rust leaf safe points (`regex`, `dfa`, `ccl`):
/// raised `QuitRequest` units (`8..32`), `OsSignal` (bit 1), and
/// `TerminationSignal` (bit 2). Still immune to `ProfilerTick` (bit 0) and
/// open-era `RingWaiter` units (bits `32..64`).
pub const LEAF_QUIT_ATTENTION_MASK: u32 = QUIT_REQUEST_MASK | (1 << 1) | (1 << 2);

const _: () = {
    assert!(QUIT_REQUEST_MASK == !0xFFu32);
    assert!((QUIT_REQUEST_MASK as u64) == (LOW32_MASK & !(QUIT_REQUEST_UNIT - 1)));
    assert!((LEAF_QUIT_ATTENTION_MASK & (1 << 0)) == 0);
};

/// Cacheline-isolated 64-bit asynchronous attention word.
#[repr(C, align(64))]
#[derive(Debug)]
pub struct AsyncAttentionWord {
    word: AtomicU64,
}

impl AsyncAttentionWord {
    pub const fn from_raw(word: AtomicU64) -> Self {
        Self { word }
    }

    #[allow(dead_code)] // Used when #[path]-included by crates/neovm-core/tests/nmjit-publication-loom.
    pub fn new() -> Self {
        Self {
            word: AtomicU64::new(0),
        }
    }

    /// Legacy 32-bit view (profiler tick + OS signal + raised quit requests).
    #[inline(always)]
    pub fn load_low32(&self) -> u32 {
        (self.word.load(Ordering::Relaxed) & LOW32_MASK) as u32
    }

    /// Full 64-bit view polled by Main's compiled `nmjit` loops (`Acquire`).
    #[inline(always)]
    pub fn load_full(&self) -> u64 {
        self.word.load(Ordering::Acquire)
    }

    /// Raw pointer to the 64-bit unified Main poll word.
    #[inline(always)]
    pub fn main_poll_word_ptr(&self) -> *const u64 {
        std::ptr::from_ref(&self.word).cast::<u64>()
    }

    /// Address of the low 32 bits (same address on little-endian targets).
    #[inline(always)]
    pub fn low32_addr(&self) -> usize {
        std::ptr::from_ref(&self.word) as usize
    }

    /// Raise a low-half bit (`ProfilerTick = 1<<0`, `OsSignal = 1<<1`, or
    /// `TerminationSignal = 1<<2`). Async-signal-safe (`fetch_or`, `SeqCst`
    /// so producer write -> raise pairs cleanly with consumer take -> load).
    #[inline(always)]
    pub fn raise_bit(&self, bit: u32) {
        self.word.fetch_or(u64::from(bit), Ordering::SeqCst);
    }

    /// Lower a low-half bit (`ProfilerTick`, `OsSignal`, or
    /// `TerminationSignal`); returns whether set.
    #[inline]
    pub fn take_bit(&self, bit: u32) -> bool {
        let mask = u64::from(bit);
        (self.word.fetch_and(!mask, Ordering::SeqCst) & mask) != 0
    }

    #[inline(always)]
    pub fn is_bit_raised(&self, bit: u32) -> bool {
        (self.load_low32() & bit) != 0
    }

    #[inline(always)]
    pub fn add_quit_unit(&self) {
        self.word.fetch_add(QUIT_REQUEST_UNIT, Ordering::SeqCst);
    }

    #[inline(always)]
    pub fn sub_quit_unit(&self) {
        self.word.fetch_sub(QUIT_REQUEST_UNIT, Ordering::SeqCst);
    }

    /// Raise one open-era `RingWaiter` attention unit in bits `32..64`.
    #[inline(always)]
    pub fn raise_ring_waiter(&self) {
        self.word.fetch_add(MAIN_RING_WAITER_UNIT, Ordering::SeqCst);
    }

    /// Lower one open-era `RingWaiter` attention unit in bits `32..64`.
    #[inline(always)]
    pub fn clear_ring_waiter(&self) {
        self.word.fetch_sub(MAIN_RING_WAITER_UNIT, Ordering::SeqCst);
    }

    #[inline(always)]
    pub fn raised_quit_requests(&self) -> u32 {
        self.load_low32() / (QUIT_REQUEST_UNIT as u32)
    }
}

const EPOCH_MASK: u32 = (1 << 24) - 1;
/// 3-bit `force_quit_count` (0, 1, 2, 3, >=4 saturated at 4) packed inside the
/// SAME atomic 64-bit `pending` word so `pending` and `force_quit_count` commit
/// atomically in ONE CAS (`#21794` F4).
const FORCE_QUIT_SHIFT: u32 = 13;
const FORCE_QUIT_MASK: u32 = 0b111;
const FORCE_QUIT_SAT: u32 = 4;
const COUNT_MASK: u64 = (1 << FORCE_QUIT_SHIFT) - 1;
const MAX_PENDING_COUNT: u32 = COUNT_MASK as u32;

const _: () = {
    assert!(FORCE_QUIT_SHIFT == 13);
    assert!(MAX_PENDING_COUNT == 8191);
    assert!(((FORCE_QUIT_MASK as u64) << FORCE_QUIT_SHIFT) & COUNT_MASK == 0);
    assert!((((FORCE_QUIT_MASK as u64) << FORCE_QUIT_SHIFT) >> 16) == 0);
};

#[inline(always)]
pub fn next_epoch(epoch: u32) -> u32 {
    epoch.wrapping_add(1) & EPOCH_MASK
}

#[inline(always)]
pub fn pack_pending_full(epoch: u32, drain_epoch: u32, force_quit_count: u32, count: u32) -> u64 {
    (u64::from(epoch & EPOCH_MASK) << 40)
        | (u64::from(drain_epoch & EPOCH_MASK) << 16)
        | (u64::from(force_quit_count.min(FORCE_QUIT_SAT) & FORCE_QUIT_MASK) << FORCE_QUIT_SHIFT)
        | u64::from(count.min(MAX_PENDING_COUNT))
}

#[inline(always)]
pub fn pack_pending_with_drain(epoch: u32, drain_epoch: u32, count: u32) -> u64 {
    pack_pending_full(epoch, drain_epoch, 0, count)
}

#[inline(always)]
#[allow(dead_code)] // Used when #[path]-included by crates/neovm-core/tests/nmjit-publication-loom.
pub fn pack_pending(epoch: u32, count: u32) -> u64 {
    pack_pending_full(epoch, 0, 0, count)
}

#[inline(always)]
pub fn epoch_of(word: u64) -> u32 {
    ((word >> 40) as u32) & EPOCH_MASK
}

#[inline(always)]
pub fn drain_epoch_of(word: u64) -> u32 {
    ((word >> 16) as u32) & EPOCH_MASK
}

#[inline(always)]
pub fn force_quit_of(word: u64) -> u32 {
    ((word >> FORCE_QUIT_SHIFT) as u32) & FORCE_QUIT_MASK
}

#[inline(always)]
pub fn count_of(word: u64) -> u32 {
    (word & COUNT_MASK) as u32
}

/// Live `(inhibit_quit, raw_quit_flag_non_nil)` snapshot evaluated at quit-poll
/// decision time (`#18052` r9 Item 1, `#21794` typed-parameter cleanup).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct QuitPollState {
    pub inhibit_quit: bool,
    pub raw_quit_flag_non_nil: bool,
}

/// Whether GNU's controlling-TTY 2nd-`C-g` emergency escape may intercept a
/// quit press (`src/keyboard.c:12650ff`; `#21794` typed-parameter cleanup).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum TtyEscapePolicy {
    Allow,
    Suppress,
}

impl TtyEscapePolicy {
    #[inline(always)]
    pub const fn from_bool(allow: bool) -> Self {
        if allow { Self::Allow } else { Self::Suppress }
    }
}

/// Single unified decision returned by [`decide_pending_quit`] and shared by
/// `try_claim_quit`, `maybe_quit_slow`, `Context::quit_pending`, and
/// `quit::quit_pending()` (`#18052` r7 R2, `#21794` F4 nit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum QuitPollDecision {
    /// Do not abort or quit (`pending == 0`, or `inhibit-quit` is non-nil
    /// below both the TTY 2nd-`C-g` emergency escape and non-TTY 3rd-`C-g`
    /// force-quit threshold).
    Continue,
    /// Controlling-TTY 2nd-`C-g` emergency escape (`keyboard.c:12650ff`):
    /// `maybe_quit_slow` invokes the TTY emergency escape and consumes 1 press
    /// without advancing `force_quit_count` or signaling `quit` if the user
    /// continues; leaf pollers (`quit_pending()`) return `false`.
    ControllingTtyEmergencyEscape,
    /// Drain owned presses and signal `quit` (either `inhibit-quit` is nil,
    /// or non-TTY 3rd-`C-g` break `count == 3` clears `inhibit-quit`).
    DrainAndSignal,
}

/// ONE decision function shared by `try_claim_quit`, `maybe_quit_slow`,
/// `Context::quit_pending`, and `quit::quit_pending()` (`#18052` r7 R2, `#21794` F4).
#[doc(hidden)]
#[inline]
pub fn decide_pending_quit(
    effective_pending: u32,
    poll: QuitPollState,
    force_quit_count: u32,
    tty_escape: TtyEscapePolicy,
) -> QuitPollDecision {
    if effective_pending == 0 {
        return QuitPollDecision::Continue;
    }
    // GNU `src/keyboard.c:12622`: on a controlling TTY (`TtyEscapePolicy::Allow`),
    // any subsequent `C-g` while `quit-flag` is already non-nil enters
    // emergency escape WITHOUT advancing `force_quit_count` (whether
    // `inhibit-quit` is nil or non-nil, `#21794` F3 / `#21864` item 8).
    if tty_escape == TtyEscapePolicy::Allow && poll.raw_quit_flag_non_nil {
        return QuitPollDecision::ControllingTtyEmergencyEscape;
    }
    if !poll.inhibit_quit {
        return QuitPollDecision::DrainAndSignal;
    }
    let has_second_press =
        (poll.raw_quit_flag_non_nil && effective_pending >= 1) || effective_pending >= 2;
    if !has_second_press {
        return QuitPollDecision::Continue;
    }
    if tty_escape == TtyEscapePolicy::Allow {
        return QuitPollDecision::ControllingTtyEmergencyEscape;
    }
    let hits_three = if !poll.raw_quit_flag_non_nil {
        effective_pending >= 3
    } else {
        force_quit_count < 3 && force_quit_count.saturating_add(effective_pending) >= 3
    };
    if hits_three {
        QuitPollDecision::DrainAndSignal
    } else {
        QuitPollDecision::Continue
    }
}

/// Shared production helper computing `(to_take, next_force_quit_count)` for a
/// winning `DrainAndSignal` claim (`#21864` items 7 & 8). Called directly by
/// both production `try_claim_quit` and Loom models (zero `cfg(test)` copy).
#[inline(always)]
fn claim_take_and_next_force_quit(
    owned: u32,
    poll: QuitPollState,
    cur_fqc: u32,
    tty_escape: TtyEscapePolicy,
) -> (u32, u32) {
    // Under `TtyEscapePolicy::Allow` with `!inhibit_quit` and
    // `!raw_quit_flag_non_nil` and `owned >= 2`: consume strictly press 1
    // (`fqc = 1`) so press 2 is evaluated on the next loop with
    // `raw_quit_flag_non_nil = true` and reaches emergency escape without
    // advancing `force_quit_count` (`#21794` F3).
    let to_take = if tty_escape == TtyEscapePolicy::Allow
        && !poll.inhibit_quit
        && !poll.raw_quit_flag_non_nil
        && owned >= 2
    {
        1
    } else {
        owned
    };
    let next_fqc = if !poll.raw_quit_flag_non_nil {
        to_take.min(FORCE_QUIT_SAT)
    } else {
        cur_fqc.saturating_add(to_take).min(FORCE_QUIT_SAT)
    };
    (to_take, next_fqc)
}

/// Number of pending presses in `word` owned by a caller subject to an
/// optional Main-callback peer baseline `(base_drain_epoch, base_pending)`
/// (#18052 r8: unwind/`let` suspensions now move owned presses out of
/// `QuitPendingProtocol` into `Context::quit_suspensions`, so `pending` holds
/// unsuspended presses only).
///
/// Shared by both `QuitRequest::owned_pending` (reader) and
/// `QuitPendingProtocol::take_owned_up_to` (CAS consumer) so reading and
/// consuming follow one single press-ownership rule.
#[inline(always)]
pub fn owned_pending_of(word: u64, baseline: Option<(u32, u32)>) -> u32 {
    let count = count_of(word);
    if count == 0 {
        return 0;
    }
    let mut owned = count;
    if let Some((base_drain, base_pending)) = baseline
        && drain_epoch_of(word) == base_drain
    {
        owned = owned.min(count.saturating_sub(base_pending));
    }
    owned
}

/// Single-claimant atomic consumption result returned by
/// [`QuitPendingProtocol::try_claim_quit`] / `QuitRequest::try_claim_quit`
/// (`PVM-ARCHITECTURE` r7 §2.3 B2 + `PARALLEL-IN-HOSTED` r6.1 A5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitClaim {
    /// No owned pending press qualifies under `inhibit_quit`, another claimant
    /// already claimed this burst, or keyboard quit is deferred to Main.
    None,
    /// Caller atomically consumed `presses` owned pending press(es) for normal
    /// quit delivery (`!inhibit_quit`). Pending dropped atomically in
    /// [`QuitPendingProtocol::pending`], so no sibling can claim the same press.
    Normal { presses: u32 },
    /// Caller atomically won the single-claimant triple-`C-g` break
    /// (`count == 3` exact, GNU `src/keyboard.c:12714-12718`, r6.1 A5) while
    /// `inhibit_quit` was non-nil. Caller must clear its active `inhibit-quit`
    /// binding, set `quit-flag = t`, and signal `quit`; siblings see
    /// [`QuitClaim::None`].
    ForceQuit { presses: u32 },
    /// Controlling-TTY 2nd-`C-g` emergency escape (`keyboard.c:12650ff`):
    /// caller observed an eligible 2nd press under `inhibit_quit` on a
    /// controlling TTY without draining pending presses yet; caller invokes
    /// the emergency-escape dialog and consumes 1 press if handled, or retries
    /// with `has_controlling_tty_escape = false` if the host declines.
    ControllingTtyEscape,
}

/// Per-`QuitRequest` atomic counter + raise/drain epochs + GNU `force_quit_count`
/// coupled to an [`AsyncAttentionWord`].
///
/// Word layout (`AtomicU64`):
/// `[24-bit raise_epoch | 24-bit drain_epoch | 3-bit force_quit_count (0..=4 sat) | 13-bit pending_count]`.
/// `raise_epoch` moves on every raise (`request_n`), `drain_epoch` moves
/// atomically inside the same CAS whenever `pending_count` transitions to zero
/// (#18052 NIT 1), and `force_quit_count` (0, 1, 2, 3, >=4) updates atomically
/// inside the **same** CAS (`#21794` F4), eliminating any two-atomic race
/// between `pending` consumption and `force_quit_count` crossing 3.
///
/// Protocol invariant (verified in Loom):
/// - Every `0 -> >0` transition on `pending` adds exactly one `QUIT_REQUEST_UNIT`
///   to `attention` (`SeqCst`).
/// - Every `>0 -> 0` transition on `pending` subtracts exactly one
///   `QUIT_REQUEST_UNIT` from `attention` (`SeqCst`).
/// - When `pending` is already `0`, a stale-set drain leaves `attention` untouched.
/// - Under [`Self::try_claim_quit`], strictly ONE claimant wins any pending
///   burst (`Normal` or `ForceQuit`); even when 2 inhibited claimants start at
///   `force_quit_count == 2` with raw `quit-flag` non-nil alongside a concurrent
///   producer, strictly AT MOST ONE wins `ForceQuit`.
#[derive(Debug)]
pub struct QuitPendingProtocol {
    pub pending: AtomicU64,
    /// Test-only (`#21794` F4 mutation control): when enabled in Loom tests,
    /// splits `force_quit_count` out of the `pending` CAS onto `split_fqc`
    /// to prove the exact pre-F4 two-atomic bug fails under Loom. Compiled out
    /// in production builds.
    #[cfg(test)]
    split_fqc_mutation: AtomicBool,
    #[cfg(test)]
    split_fqc: AtomicU32,
}

impl QuitPendingProtocol {
    #[allow(dead_code)] // Used when #[path]-included by crates/neovm-core/tests/nmjit-publication-loom.
    pub fn new() -> Self {
        Self {
            pending: AtomicU64::new(0),
            #[cfg(test)]
            split_fqc_mutation: AtomicBool::new(false),
            #[cfg(test)]
            split_fqc: AtomicU32::new(0),
        }
    }

    /// Test-only (`#21794` F4 negative control): toggle splitting
    /// `force_quit_count` outside the `pending` CAS inside production
    /// `try_claim_quit`.
    #[cfg(test)]
    #[allow(dead_code)] // Used when #[path]-included by crates/neovm-core/tests/nmjit-publication-loom.
    pub fn enable_split_fqc_mutation_for_test(&self, initial_fqc: u32) {
        self.split_fqc.store(initial_fqc, Ordering::Release);
        self.split_fqc_mutation.store(true, Ordering::Release);
    }

    #[inline(always)]
    pub fn force_quit_count(&self) -> u32 {
        #[cfg(test)]
        if self.split_fqc_mutation.load(Ordering::Acquire) {
            return self.split_fqc.load(Ordering::Acquire);
        }
        force_quit_of(self.pending.load(Ordering::Acquire))
    }

    #[inline(always)]
    pub fn clear_force_quit_count(&self) {
        #[cfg(test)]
        if self.split_fqc_mutation.load(Ordering::Acquire) {
            self.split_fqc.store(0, Ordering::Release);
            return;
        }
        let _ = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                Some(pack_pending_full(
                    epoch_of(word),
                    drain_epoch_of(word),
                    0,
                    count_of(word),
                ))
            });
    }

    /// Advance GNU's `force_quit_count` (`src/keyboard.c:12715-12719`) at press
    /// time for `presses` quit-character interrupts arriving when raw
    /// `Vquit_flag` was `raw_quit_flag_was_nil` via ONE atomic `fetch_update`
    /// RMW on `self.pending` (zero load-then-store race, #18052 r6 F4 / #21794 F4):
    /// press 1 computes `raw_quit_flag_was_nil ? 1 : force_quit_count + 1`, and
    /// each additional press in the burst increments by 1 (saturated at 4 so
    /// exact `count == 3` fires strictly once). Nothing resets `force_quit_count`
    /// on `quit-flag = nil`, matching GNU.
    #[inline]
    pub fn advance_force_quit_for_presses(&self, raw_quit_flag_was_nil: bool, presses: u32) -> u32 {
        if presses == 0 {
            return self.force_quit_count();
        }
        #[cfg(test)]
        if self.split_fqc_mutation.load(Ordering::Acquire) {
            let mut next = 0u32;
            let _ = self
                .split_fqc
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                    next = if raw_quit_flag_was_nil {
                        presses.min(FORCE_QUIT_SAT)
                    } else {
                        cur.saturating_add(presses).min(FORCE_QUIT_SAT)
                    };
                    Some(next)
                });
            return next;
        }
        let mut next = 0u32;
        let _ = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                let cur = force_quit_of(word);
                next = if raw_quit_flag_was_nil {
                    presses.min(FORCE_QUIT_SAT)
                } else {
                    cur.saturating_add(presses).min(FORCE_QUIT_SAT)
                };
                Some(pack_pending_full(
                    epoch_of(word),
                    drain_epoch_of(word),
                    next,
                    count_of(word),
                ))
            });
        next
    }

    /// Single-claimant atomic consumption of owned pending `C-g` presses
    /// (`PVM-ARCHITECTURE` r7 §2.3 B2 + `PARALLEL-IN-HOSTED` r6.1 A5 + `#21794` F3/F4).
    ///
    /// Non-blocking guarantee: ONE lock-free CAS loop on `self.pending`
    /// updating `pending_count`, `drain_epoch`, AND `force_quit_count` together:
    /// no lock, no poll, no allocation. Safe to call from Main's park and
    /// stop-acknowledgement paths (G6/F6) and from `nmjit` poll slow paths (B5).
    ///
    /// Calls the shared [`decide_pending_quit`] inside the CAS closure so
    /// `try_claim_quit`, `maybe_quit_slow`, and `quit_pending()` obey ONE
    /// decision rule. Controlling-TTY emergency-escape presses return
    /// [`QuitClaim::ControllingTtyEscape`] without consuming or advancing
    /// `force_quit_count` (GNU `src/keyboard.c:12650-12714`, `#21794` F3).
    pub fn try_claim_quit(
        &self,
        poll: QuitPollState,
        tty_escape: TtyEscapePolicy,
        baseline: Option<(u32, u32)>,
        attention: &AsyncAttentionWord,
    ) -> QuitClaim {
        let initial = self.pending.load(Ordering::Acquire);
        let initial_owned = owned_pending_of(initial, baseline);
        if initial_owned == 0 {
            return QuitClaim::None;
        }

        #[cfg(test)]
        let use_split_mutation = self.split_fqc_mutation.load(Ordering::Acquire);

        let mut taken = 0u32;
        let mut claim = QuitClaim::None;
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                let owned = owned_pending_of(word, baseline);
                if owned == 0 {
                    taken = 0;
                    claim = QuitClaim::None;
                    return None;
                }
                let cur_fqc = {
                    #[cfg(test)]
                    {
                        if use_split_mutation {
                            self.split_fqc.load(Ordering::Acquire)
                        } else {
                            force_quit_of(word)
                        }
                    }
                    #[cfg(not(test))]
                    {
                        force_quit_of(word)
                    }
                };
                match decide_pending_quit(owned, poll, cur_fqc, tty_escape) {
                    QuitPollDecision::Continue => {
                        taken = 0;
                        claim = QuitClaim::None;
                        return None;
                    }
                    QuitPollDecision::ControllingTtyEmergencyEscape => {
                        taken = 0;
                        claim = QuitClaim::ControllingTtyEscape;
                        return None;
                    }
                    QuitPollDecision::DrainAndSignal => {}
                }
                let (to_take, next_fqc) =
                    claim_take_and_next_force_quit(owned, poll, cur_fqc, tty_escape);
                #[cfg(test)]
                let next_fqc = if use_split_mutation {
                    force_quit_of(word)
                } else {
                    next_fqc
                };
                taken = to_take;
                claim = if poll.inhibit_quit {
                    QuitClaim::ForceQuit { presses: to_take }
                } else {
                    QuitClaim::Normal { presses: to_take }
                };
                let remaining = count_of(word) - to_take;
                let next_drain = if remaining == 0 {
                    next_epoch(drain_epoch_of(word))
                } else {
                    drain_epoch_of(word)
                };
                Some(pack_pending_full(
                    epoch_of(word),
                    next_drain,
                    next_fqc,
                    remaining,
                ))
            });

        if let Ok(prev) = prev {
            if taken != 0 && count_of(prev) == taken {
                attention.sub_quit_unit();
            }
            #[cfg(test)]
            if use_split_mutation && taken != 0 {
                let _ = self.advance_force_quit_for_presses(!poll.raw_quit_flag_non_nil, taken);
            }
            claim
        } else {
            claim
        }
    }

    pub fn request_n(&self, count: u32, attention: &AsyncAttentionWord) {
        if count == 0 {
            return;
        }
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                Some(pack_pending_full(
                    next_epoch(epoch_of(word)),
                    drain_epoch_of(word),
                    force_quit_of(word),
                    count_of(word).saturating_add(count),
                ))
            })
            .unwrap_or_else(|word| word);
        if count_of(prev) == 0 {
            attention.add_quit_unit();
        }
    }

    pub fn take_count(&self, attention: &AsyncAttentionWord) -> u32 {
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                let next_drain = if count_of(word) != 0 {
                    next_epoch(drain_epoch_of(word))
                } else {
                    drain_epoch_of(word)
                };
                Some(pack_pending_full(
                    epoch_of(word),
                    next_drain,
                    force_quit_of(word),
                    0,
                ))
            })
            .unwrap_or_else(|word| word);
        let count = count_of(prev);
        if count != 0 {
            attention.sub_quit_unit();
        }
        count
    }

    pub fn take_if_epoch(&self, epoch: u32, attention: &AsyncAttentionWord) -> Option<u32> {
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                if epoch_of(word) != epoch {
                    return None;
                }
                let next_drain = if count_of(word) != 0 {
                    next_epoch(drain_epoch_of(word))
                } else {
                    drain_epoch_of(word)
                };
                Some(pack_pending_full(epoch, next_drain, force_quit_of(word), 0))
            })
            .ok()?;
        let count = count_of(prev);
        if count != 0 {
            attention.sub_quit_unit();
        }
        Some(count)
    }

    pub fn consume_n(&self, limit: u32, attention: &AsyncAttentionWord) -> u32 {
        if limit == 0 {
            return 0;
        }
        let mut taken = 0u32;
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                let count = count_of(word);
                if count == 0 {
                    taken = 0;
                    return None;
                }
                let take = count.min(limit);
                taken = take;
                let remaining = count - take;
                let next_drain = if remaining == 0 {
                    next_epoch(drain_epoch_of(word))
                } else {
                    drain_epoch_of(word)
                };
                Some(pack_pending_full(
                    epoch_of(word),
                    next_drain,
                    force_quit_of(word),
                    remaining,
                ))
            });
        if let Ok(prev) = prev {
            if taken != 0 && count_of(prev) == taken {
                attention.sub_quit_unit();
            }
            taken
        } else {
            0
        }
    }

    pub fn consume_n_if_drain_epoch(
        &self,
        limit: u32,
        expected_drain_epoch: u32,
        attention: &AsyncAttentionWord,
    ) -> u32 {
        if limit == 0 {
            return 0;
        }
        let mut taken = 0u32;
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                if drain_epoch_of(word) != expected_drain_epoch {
                    taken = 0;
                    return None;
                }
                let count = count_of(word);
                if count == 0 {
                    taken = 0;
                    return None;
                }
                let take = count.min(limit);
                taken = take;
                let remaining = count - take;
                let next_drain = if remaining == 0 {
                    next_epoch(expected_drain_epoch)
                } else {
                    expected_drain_epoch
                };
                Some(pack_pending_full(
                    epoch_of(word),
                    next_drain,
                    force_quit_of(word),
                    remaining,
                ))
            });
        if let Ok(prev) = prev {
            if taken != 0 && count_of(prev) == taken {
                attention.sub_quit_unit();
            }
            taken
        } else {
            0
        }
    }

    pub fn consume_one(&self, attention: &AsyncAttentionWord) -> bool {
        self.consume_n(1, attention) != 0
    }

    /// Consume up to `limit` presses strictly within [`owned_pending_of`] in
    /// ONE atomic CAS on `pending`, releasing the `QUIT_REQUEST_UNIT` and
    /// bumping `drain_epoch` iff the remaining count reaches zero (#18052 r8).
    pub fn take_owned_up_to(
        &self,
        limit: u32,
        baseline: Option<(u32, u32)>,
        attention: &AsyncAttentionWord,
    ) -> u32 {
        if limit == 0 {
            return 0;
        }
        let mut taken = 0u32;
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                let owned = owned_pending_of(word, baseline);
                let take = owned.min(limit);
                if take == 0 {
                    taken = 0;
                    return None;
                }
                taken = take;
                let remaining = count_of(word) - take;
                let next_drain = if remaining == 0 {
                    next_epoch(drain_epoch_of(word))
                } else {
                    drain_epoch_of(word)
                };
                Some(pack_pending_full(
                    epoch_of(word),
                    next_drain,
                    force_quit_of(word),
                    remaining,
                ))
            });
        if let Ok(prev) = prev {
            if taken != 0 && count_of(prev) == taken {
                attention.sub_quit_unit();
            }
            taken
        } else {
            0
        }
    }

    pub fn take_owned(&self, baseline: Option<(u32, u32)>, attention: &AsyncAttentionWord) -> u32 {
        self.take_owned_up_to(u32::MAX, baseline, attention)
    }

    /// Consume ALL presses strictly within [`owned_pending_of`] ONLY if
    /// `epoch_of(word) == expected_epoch` (single atomic CAS on `pending`),
    /// returning `None` if the raise epoch moved (#18052 r6 F2a / r8).
    pub fn take_owned_if_epoch(
        &self,
        expected_epoch: u32,
        baseline: Option<(u32, u32)>,
        attention: &AsyncAttentionWord,
    ) -> Option<u32> {
        let mut taken = 0u32;
        let mut epoch_matched = false;
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                if epoch_of(word) != expected_epoch {
                    epoch_matched = false;
                    taken = 0;
                    return None;
                }
                epoch_matched = true;
                let owned = owned_pending_of(word, baseline);
                if owned == 0 {
                    taken = 0;
                    return None;
                }
                taken = owned;
                let remaining = count_of(word) - owned;
                let next_drain = if remaining == 0 {
                    next_epoch(drain_epoch_of(word))
                } else {
                    drain_epoch_of(word)
                };
                Some(pack_pending_full(
                    expected_epoch,
                    next_drain,
                    force_quit_of(word),
                    remaining,
                ))
            });
        match prev {
            Ok(prev) => {
                if taken != 0 && count_of(prev) == taken {
                    attention.sub_quit_unit();
                }
                Some(taken)
            }
            Err(_) if epoch_matched => Some(0),
            Err(_) => None,
        }
    }

    #[allow(dead_code)] // Used when #[path]-included by crates/neovm-core/tests/nmjit-publication-loom.
    pub fn take_above_baseline(
        &self,
        base_drain_epoch: u32,
        base_pending: u32,
        attention: &AsyncAttentionWord,
    ) -> u32 {
        self.take_owned(Some((base_drain_epoch, base_pending)), attention)
    }
}
