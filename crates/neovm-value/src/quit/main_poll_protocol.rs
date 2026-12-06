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
const COUNT_MASK: u64 = 0xFFFF;

#[inline(always)]
pub fn next_epoch(epoch: u32) -> u32 {
    epoch.wrapping_add(1) & EPOCH_MASK
}

#[inline(always)]
pub fn pack_pending_with_drain(epoch: u32, drain_epoch: u32, count: u32) -> u64 {
    (u64::from(epoch & EPOCH_MASK) << 40)
        | (u64::from(drain_epoch & EPOCH_MASK) << 16)
        | u64::from(count.min(u32::from(u16::MAX)))
}

#[inline(always)]
pub fn pack_pending(epoch: u32, count: u32) -> u64 {
    pack_pending_with_drain(epoch, 0, count)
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
pub fn count_of(word: u64) -> u32 {
    (word & COUNT_MASK) as u32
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

/// Per-`QuitRequest` atomic counter + raise/drain epochs coupled to an
/// [`AsyncAttentionWord`].
///
/// Word layout (`AtomicU64`): `[24-bit raise_epoch | 24-bit drain_epoch | 16-bit pending_count]`.
/// `raise_epoch` moves on every raise (`request_n`), and `drain_epoch` moves
/// atomically inside the same CAS whenever `pending_count` transitions to zero
/// (#18052 NIT 1).
///
/// Protocol invariant (verified in Loom):
/// - Every `0 -> >0` transition on `pending` adds exactly one `QUIT_REQUEST_UNIT`
///   to `attention` (`SeqCst`).
/// - Every `>0 -> 0` transition on `pending` (`take_count`, `take_if_epoch`,
///   `consume_one`, `consume_n`, `consume_n_if_drain_epoch`,
///   `take_effective_for_suspended`, `take_above_baseline`) subtracts exactly
///   one `QUIT_REQUEST_UNIT` from `attention` (`SeqCst`).
/// - When `pending` is already `0`, a stale-set drain leaves `attention` untouched.
#[derive(Debug)]
pub struct QuitPendingProtocol {
    pub pending: AtomicU64,
}

impl QuitPendingProtocol {
    pub fn new() -> Self {
        Self {
            pending: AtomicU64::new(0),
        }
    }

    pub fn request_n(&self, count: u32, attention: &AsyncAttentionWord) {
        if count == 0 {
            return;
        }
        let prev = self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                Some(pack_pending_with_drain(
                    next_epoch(epoch_of(word)),
                    drain_epoch_of(word),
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
                Some(pack_pending_with_drain(epoch_of(word), next_drain, 0))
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
                Some(pack_pending_with_drain(epoch, next_drain, 0))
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
                Some(pack_pending_with_drain(
                    epoch_of(word),
                    next_drain,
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
                Some(pack_pending_with_drain(
                    epoch_of(word),
                    next_drain,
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
                Some(pack_pending_with_drain(
                    epoch_of(word),
                    next_drain,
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
                Some(pack_pending_with_drain(
                    expected_epoch,
                    next_drain,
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

    pub fn take_above_baseline(
        &self,
        base_drain_epoch: u32,
        base_pending: u32,
        attention: &AsyncAttentionWord,
    ) -> u32 {
        self.take_owned(Some((base_drain_epoch, base_pending)), attention)
    }
}
