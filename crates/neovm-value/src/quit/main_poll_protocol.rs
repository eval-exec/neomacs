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
//!   - Bit `1` (`1 << 1`): `OsSignal` (handled OS signals AND fatal termination
//!     signals such as `SIGTERM` -> `kill-emacs`)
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

    /// Raise a low-half bit (`ProfilerTick = 1<<0` or `OsSignal = 1<<1`).
    /// Async-signal-safe (`fetch_or`).
    #[inline(always)]
    pub fn raise_bit(&self, bit: u32) {
        self.word.fetch_or(u64::from(bit), Ordering::Release);
    }

    /// Lower a low-half bit (`ProfilerTick` or `OsSignal`); returns whether set.
    #[inline]
    pub fn take_bit(&self, bit: u32) -> bool {
        let mask = u64::from(bit);
        (self.word.fetch_and(!mask, Ordering::AcqRel) & mask) != 0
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

#[inline(always)]
pub fn pack_pending(epoch: u32, count: u32) -> u64 {
    (u64::from(epoch) << 32) | u64::from(count)
}

#[inline(always)]
pub fn epoch_of(word: u64) -> u32 {
    (word >> 32) as u32
}

#[inline(always)]
pub fn count_of(word: u64) -> u32 {
    word as u32
}

/// Per-`QuitRequest` atomic counter + epoch coupled to an [`AsyncAttentionWord`].
///
/// Protocol invariant (verified in Loom):
/// - Every `0 -> >0` transition on `pending` adds exactly one `QUIT_REQUEST_UNIT`
///   to `attention` (`SeqCst`).
/// - Every `>0 -> 0` transition on `pending` (Main-only drain: `take_count`,
///   `take_if_epoch`, `consume_one`) subtracts exactly one `QUIT_REQUEST_UNIT`
///   from `attention` (`SeqCst`).
/// - When `pending` is already `0`, a stale-set drain leaves `attention` untouched
///   (and if `main_hint` is used standalone without `attention`, clears it with a
///   `SeqCst` Dekker recheck of `pending`).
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
                Some(pack_pending(
                    epoch_of(word).wrapping_add(1),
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
                Some(pack_pending(epoch_of(word), 0))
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
                (epoch_of(word) == epoch).then_some(pack_pending(epoch, 0))
            })
            .ok()?;
        let count = count_of(prev);
        if count != 0 {
            attention.sub_quit_unit();
        }
        Some(count)
    }

    pub fn consume_one(&self, attention: &AsyncAttentionWord) -> bool {
        match self
            .pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                count_of(word)
                    .checked_sub(1)
                    .map(|count| pack_pending(epoch_of(word), count))
            }) {
            Ok(prev) if count_of(prev) == 1 => {
                attention.sub_quit_unit();
                true
            }
            Ok(_) => true,
            Err(_) => false,
        }
    }
}
