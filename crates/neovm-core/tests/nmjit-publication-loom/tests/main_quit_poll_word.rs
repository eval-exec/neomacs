//! Loom verification of the EXACT production unified 64-bit `AsyncAttentionWord`
//! and `QuitPendingProtocol` (`crates/neovm-value/src/quit/main_poll_protocol.rs`).
//!
//! Includes `main_poll_protocol.rs` directly via `#[path]` compiled against
//! `loom::sync` so Loom verifies the production implementation rather than a
//! hand-copied model.
//!
//! Verifies:
//! 1. Concurrent `QuitPendingProtocol::request_n` and Main's `take_count`
//!    preserve exact quiescent attention accounting: if a press remains unread
//!    (`pending > 0`), `AsyncAttentionWord::load_full()` is nonzero; if all
//!    presses were drained (`pending == 0`), `load_full()` returns to `0`.
//! 2. Two concurrent `QuitRequest` producers racing Main's `take_count`
//!    preserve exact quiescent accounting (no lost quit unit, no leaked unit).
//! 3. Concurrent `QuitRequest`, high-32 `RingWaiter` (`raise_ring_waiter` /
//!    `clear_ring_waiter`), and low-32 `ProfilerTick`/`OsSignal` bits compose
//!    on the single 64-bit `AsyncAttentionWord` without interference.
//! 4. Negative controls fail under Loom when a producer omits `add_quit_unit`
//!    (hiding a pending quit from Main's 64-bit poll word) or when a consumer
//!    unconditionally subtracts a unit on an empty drain (corrupting the word).

mod support;

mod sync {
    pub(super) use loom::sync::atomic::{AtomicU64, Ordering};
}

#[allow(dead_code)]
#[path = "../../../../neovm-value/src/quit/main_poll_protocol.rs"]
mod main_poll_protocol;

use loom::sync::Arc;
use loom::sync::atomic::Ordering;
use loom::thread;

use main_poll_protocol::{
    AsyncAttentionWord, MAIN_RING_WAITER_UNIT, QUIT_REQUEST_UNIT, QuitPendingProtocol, count_of,
    epoch_of, pack_pending,
};

struct UnifiedPollFixture {
    attention: AsyncAttentionWord,
    quit: QuitPendingProtocol,
}

impl UnifiedPollFixture {
    fn new() -> Self {
        Self {
            attention: AsyncAttentionWord::new(),
            quit: QuitPendingProtocol::new(),
        }
    }
}

#[test]
fn quit_request_and_drain_preserve_quiescent_attention_and_never_lose_press() {
    support::check(3, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        // Seed one pending press so Main's drain runs concurrently with a
        // fresh producer press.
        fx.quit.request_n(1, &fx.attention);

        let fx_prod = Arc::clone(&fx);
        let fx_main = Arc::clone(&fx);

        let t_prod = thread::spawn(move || {
            fx_prod.quit.request_n(1, &fx_prod.attention);
        });
        let t_main = thread::spawn(move || fx_main.quit.take_count(&fx_main.attention));

        t_prod.join().unwrap();
        let taken = t_main.join().unwrap();

        let remaining = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert_eq!(taken + remaining, 2, "no quit press may be lost");
        let full = fx.attention.load_full();
        if remaining > 0 {
            assert_eq!(
                full, QUIT_REQUEST_UNIT,
                "pending={remaining} must keep QUIT_REQUEST_UNIT raised (got {full:#x})"
            );
        } else {
            assert_eq!(
                full, 0,
                "drained pending==0 must leave attention word clear (got {full:#x})"
            );
        }
    });
}

#[test]
fn two_quit_producers_and_consumer_preserve_exact_attention_balance() {
    support::check(4, || {
        let fx = Arc::new(UnifiedPollFixture::new());

        let fx_p1 = Arc::clone(&fx);
        let fx_p2 = Arc::clone(&fx);
        let fx_main = Arc::clone(&fx);

        let t_p1 = thread::spawn(move || {
            fx_p1.quit.request_n(1, &fx_p1.attention);
        });
        let t_p2 = thread::spawn(move || {
            fx_p2.quit.request_n(1, &fx_p2.attention);
        });
        let t_main = thread::spawn(move || fx_main.quit.take_count(&fx_main.attention));

        t_p1.join().unwrap();
        t_p2.join().unwrap();
        let taken = t_main.join().unwrap();

        let remaining = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert_eq!(taken + remaining, 2, "both producer presses accounted for");
        let expected = if remaining > 0 { QUIT_REQUEST_UNIT } else { 0 };
        assert_eq!(
            fx.attention.load_full(),
            expected,
            "quiescent attention word must match remaining={remaining}"
        );
    });
}

#[test]
fn unified_attention_word_composes_quit_ring_waiter_and_os_signal_without_interference() {
    support::check(4, || {
        let fx = Arc::new(UnifiedPollFixture::new());

        let fx_quit = Arc::clone(&fx);
        let fx_ring = Arc::clone(&fx);
        let fx_sig = Arc::clone(&fx);

        let t_quit = thread::spawn(move || {
            fx_quit.quit.request_n(1, &fx_quit.attention);
            let _ = fx_quit.quit.take_count(&fx_quit.attention);
        });
        let t_ring = thread::spawn(move || {
            fx_ring.attention.raise_ring_waiter();
            // While raised, Main's 64-bit poll word MUST be nonzero.
            assert_ne!(fx_ring.attention.load_full(), 0);
            fx_ring.attention.clear_ring_waiter();
        });
        let t_sig = thread::spawn(move || {
            fx_sig.attention.raise_bit(1 << 1); // AsyncSource::OsSignal
            assert_ne!(fx_sig.attention.load_full(), 0);
            assert!(fx_sig.attention.take_bit(1 << 1));
        });

        t_quit.join().unwrap();
        t_ring.join().unwrap();
        t_sig.join().unwrap();

        assert_eq!(count_of(fx.quit.pending.load(Ordering::SeqCst)), 0);
        assert_eq!(fx.attention.load_low32(), 0);
        assert_eq!(
            fx.attention.load_full(),
            0,
            "disjoint low-32 bits, quit units, and high-32 RingWaiter units must cancel cleanly to 0"
        );
        // Verify high-32 RingWaiter does not leak into low-32 legacy view.
        fx.attention.raise_ring_waiter();
        assert_eq!(fx.attention.load_low32(), 0);
        assert_eq!(fx.attention.load_full(), MAIN_RING_WAITER_UNIT);
        fx.attention.clear_ring_waiter();
        assert_eq!(fx.attention.load_full(), 0);
    });
}

#[test]
fn negative_control_omitting_quit_attention_unit_hides_pending_quit_from_main_poll() {
    support::negative(
        2,
        "NEGATIVE CONTROL: pending quit hidden from unified poll word",
        || {
            let fx = Arc::new(UnifiedPollFixture::new());
            let fx_prod = Arc::clone(&fx);

            // Buggy producer updates `pending` without calling `add_quit_unit`.
            let t_prod = thread::spawn(move || {
                let _ = fx_prod
                    .quit
                    .pending
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |w| {
                        Some(pack_pending(
                            epoch_of(w).wrapping_add(1),
                            count_of(w).saturating_add(1),
                        ))
                    });
            });

            t_prod.join().unwrap();
            if count_of(fx.quit.pending.load(Ordering::SeqCst)) > 0
                && fx.attention.load_full() == 0
            {
                panic!("NEGATIVE CONTROL: pending quit hidden from unified poll word");
            }
        },
    );
}

#[test]
fn negative_control_always_subtracting_quit_unit_corrupts_attention_word() {
    support::negative(
        1,
        "NEGATIVE CONTROL: unmatched sub_quit_unit corrupted attention word",
        || {
            let fx = Arc::new(UnifiedPollFixture::new());
            // Buggy drain unconditionally subtracts QUIT_REQUEST_UNIT even when
            // pending was already 0.
            let prev = fx
                .quit
                .pending
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |w| {
                    Some(pack_pending(epoch_of(w), 0))
                })
                .unwrap_or_else(|w| w);
            assert_eq!(count_of(prev), 0);
            fx.attention.sub_quit_unit();
            if fx.attention.load_full() != 0 {
                panic!("NEGATIVE CONTROL: unmatched sub_quit_unit corrupted attention word");
            }
        },
    );
}
