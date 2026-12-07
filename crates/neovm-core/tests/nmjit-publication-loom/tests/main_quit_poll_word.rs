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
    drain_epoch_of, epoch_of, pack_pending,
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
                let _ =
                    fx_prod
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
            if count_of(fx.quit.pending.load(Ordering::SeqCst)) > 0 && fx.attention.load_full() == 0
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

#[test]
fn consume_n_if_drain_epoch_concurrent_with_request_preserves_unit_and_epoch_guard() {
    support::check(2, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        // Seed 1 press and capture its drain_epoch.
        fx.quit.request_n(1, &fx.attention);
        let initial_word = fx.quit.pending.load(Ordering::SeqCst);
        let d0 = drain_epoch_of(initial_word);
        assert_eq!(fx.attention.raised_quit_requests(), 1);

        let fx_prod = Arc::clone(&fx);
        let t_prod = thread::spawn(move || {
            fx_prod.quit.request_n(1, &fx_prod.attention);
        });

        let taken = fx.quit.consume_n_if_drain_epoch(1, d0, &fx.attention);
        assert_eq!(taken, 1);
        t_prod.join().unwrap();

        // Exactly 1 press (from t_prod) must remain with 1 QUIT_REQUEST_UNIT.
        let rem = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert_eq!(rem, 1);
        assert_eq!(fx.attention.raised_quit_requests(), 1);

        // Drain to zero -> drain_epoch advances -> stale d0 guard MUST take 0.
        assert_eq!(fx.quit.take_count(&fx.attention), 1);
        assert_eq!(fx.attention.load_full(), 0);
        fx.quit.request_n(1, &fx.attention);
        assert_eq!(
            fx.quit.consume_n_if_drain_epoch(1, d0, &fx.attention),
            0,
            "stale drain_epoch must not consume presses from a fresh drain era"
        );
        assert_eq!(fx.quit.take_count(&fx.attention), 1);
        assert_eq!(fx.attention.load_full(), 0);
    });
}

#[test]
fn suspend_move_out_and_restore_concurrent_with_request_preserves_press_and_unit() {
    support::check(2, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        // Seed 1 outer press, then suspend it via r8's move-out protocol:
        // pending AND ASYNC_ATTENTION both drop to 0 while suspended (N2).
        fx.quit.request_n(1, &fx.attention);
        let saved = fx.quit.take_owned(None, &fx.attention);
        assert_eq!(saved, 1);
        assert_eq!(fx.attention.load_full(), 0);

        let fx_prod = Arc::clone(&fx);
        let t_prod = thread::spawn(move || {
            fx_prod.quit.request_n(1, &fx_prod.attention);
        });

        // Inner scope drains any new press arriving concurrently, then outer
        // scope restores `saved` via `request_n(saved)`.
        let inner_took = fx.quit.take_owned(None, &fx.attention);
        fx.quit.request_n(saved, &fx.attention);
        t_prod.join().unwrap();

        let rem = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert!(inner_took == 0 || inner_took == 1);
        assert_eq!(inner_took + rem, 2);
        assert_eq!(fx.attention.raised_quit_requests(), 1);

        // Final drain clears both attention unit and pending count to 0.
        assert_eq!(fx.quit.take_count(&fx.attention), rem);
        assert_eq!(fx.attention.load_full(), 0);
    });
}

#[test]
fn take_above_baseline_concurrent_with_request_preserves_peer_baseline_and_unit() {
    support::check(2, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        // Seed 1 peer baseline press and capture (drain_epoch, pending).
        fx.quit.request_n(1, &fx.attention);
        let base = fx.quit.pending.load(Ordering::SeqCst);
        let base_drain = drain_epoch_of(base);
        let base_pending = count_of(base);

        let fx_prod = Arc::clone(&fx);
        let t_prod = thread::spawn(move || {
            fx_prod.quit.request_n(1, &fx_prod.attention);
        });

        let took = fx
            .quit
            .take_above_baseline(base_drain, base_pending, &fx.attention);
        t_prod.join().unwrap();

        // Peer's baseline press MUST remain pending with QUIT_REQUEST_UNIT raised.
        let rem = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert!(took == 0 || took == 1);
        assert_eq!(took + rem, 2);
        assert_eq!(fx.attention.raised_quit_requests(), 1);

        // Final drain clears everything back to 0.
        assert_eq!(fx.quit.take_count(&fx.attention), rem);
        assert_eq!(fx.attention.load_full(), 0);
    });
}

#[test]
fn two_consumers_main_baseline_and_peer_race_with_request() {
    support::check(3, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        // Seed 1 peer press and capture Main's callback baseline (drain_epoch, pending).
        fx.quit.request_n(1, &fx.attention);
        let base = fx.quit.pending.load(Ordering::SeqCst);
        let base_drain = drain_epoch_of(base);
        let base_pending = count_of(base);

        // Thread 1 (producer): raises 1 new press (total raised = 2).
        let fx_prod = Arc::clone(&fx);
        let t_prod = thread::spawn(move || {
            fx_prod.quit.request_n(1, &fx_prod.attention);
        });
        // Thread 2 (peer consumer, no baseline): consumes all pending presses it owns.
        let fx_peer = Arc::clone(&fx);
        let t_peer = thread::spawn(move || fx_peer.quit.take_owned(None, &fx_peer.attention));

        // Main consumer (baseline = 1): can only ever take presses above peer's baseline.
        let main_took = fx
            .quit
            .take_owned(Some((base_drain, base_pending)), &fx.attention);
        t_prod.join().unwrap();
        let peer_took = t_peer.join().unwrap();

        let rem = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert_eq!(
            main_took + peer_took + rem,
            2,
            "press conservation across producer + two consumers"
        );
        assert_eq!(
            fx.attention.raised_quit_requests(),
            u32::from(rem != 0),
            "attention unit must match remaining != 0"
        );
        let final_drained = fx.quit.take_count(&fx.attention);
        assert_eq!(final_drained, rem);
        assert_eq!(fx.attention.load_full(), 0);
    });
}

#[test]
fn two_consumers_take_owned_and_consume_one_owned_race_with_request() {
    support::check(3, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        fx.quit.request_n(2, &fx.attention);

        let fx_prod = Arc::clone(&fx);
        let t_prod = thread::spawn(move || {
            fx_prod.quit.request_n(1, &fx_prod.attention);
        });
        let fx_one = Arc::clone(&fx);
        let t_one = thread::spawn(move || fx_one.quit.take_owned_up_to(1, None, &fx_one.attention));

        let took_all = fx.quit.take_owned(None, &fx.attention);
        t_prod.join().unwrap();
        let took_one = t_one.join().unwrap();
        assert!(
            took_one <= 1,
            "take_owned_up_to(1) must take at most 1 press"
        );

        let rem = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert_eq!(took_all + took_one + rem, 3);
        assert_eq!(fx.attention.raised_quit_requests(), u32::from(rem != 0));
        assert_eq!(fx.quit.take_count(&fx.attention), rem);
        assert_eq!(fx.attention.load_full(), 0);
    });
}

#[test]
fn baseline_suspend_and_restore_cycle_preserves_peer_press_and_attention_unit() {
    support::check(2, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        // Seed 1 peer press (baseline=1), then 1 Main press (total=2).
        fx.quit.request_n(1, &fx.attention);
        let base_word = fx.quit.pending.load(Ordering::SeqCst);
        let baseline = (drain_epoch_of(base_word), count_of(base_word));
        fx.quit.request_n(1, &fx.attention);

        let fx_prod = Arc::clone(&fx);
        let t_prod = thread::spawn(move || {
            fx_prod.quit.request_n(1, &fx_prod.attention);
        });

        // Main suspends ONLY its owned presses above baseline (moving them out
        // of QuitPendingProtocol) and then restores them via request_n.
        let suspended = fx.quit.take_owned(Some(baseline), &fx.attention);
        assert!(
            suspended <= 2,
            "baseline must preserve peer press while suspending Main presses"
        );
        if suspended != 0 {
            fx.quit.request_n(suspended, &fx.attention);
        }
        t_prod.join().unwrap();

        let rem = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert_eq!(rem, 3, "peer press + restored Main presses + new press = 3");
        assert_eq!(fx.attention.raised_quit_requests(), 1);
        assert_eq!(fx.quit.take_count(&fx.attention), rem);
        assert_eq!(fx.attention.load_full(), 0);
    });
}

#[test]
fn take_owned_if_epoch_concurrent_with_request_and_baseline() {
    support::check(2, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        fx.quit.request_n(1, &fx.attention);
        let base_word = fx.quit.pending.load(Ordering::SeqCst);
        let baseline = (drain_epoch_of(base_word), count_of(base_word));
        // Raise a 2nd press owned above baseline and observe its epoch.
        fx.quit.request_n(1, &fx.attention);
        let obs_word = fx.quit.pending.load(Ordering::SeqCst);
        let obs_epoch = epoch_of(obs_word);

        let fx_prod = Arc::clone(&fx);
        let t_prod = thread::spawn(move || {
            fx_prod.quit.request_n(1, &fx_prod.attention);
        });

        let res = fx
            .quit
            .take_owned_if_epoch(obs_epoch, Some(baseline), &fx.attention);
        t_prod.join().unwrap();

        let rem = count_of(fx.quit.pending.load(Ordering::SeqCst));
        match res {
            Some(took) => {
                assert_eq!(
                    took, 1,
                    "epoch matched: must take strictly the 1 press above baseline"
                );
                assert_eq!(rem, 2, "baseline press + producer press must remain");
            }
            None => {
                assert_eq!(rem, 3, "epoch moved: must take 0 presses");
            }
        }
        assert_eq!(fx.attention.raised_quit_requests(), 1);
        assert_eq!(fx.quit.take_count(&fx.attention), rem);
        assert_eq!(fx.attention.load_full(), 0);
    });
}

#[test]
#[should_panic(expected = "negative control: unscoped take stole guarded press")]
fn negative_control_unscoped_take_violates_baseline_and_suspension() {
    support::check(2, || {
        let fx = Arc::new(UnifiedPollFixture::new());
        fx.quit.request_n(1, &fx.attention);
        // Deliberately drop the baseline guard by calling raw `take_owned(None)`:
        // the invariant below MUST fire, proving the Loom harness catches guard omissions.
        let _stole = fx.quit.take_owned(None, &fx.attention);
        let rem = count_of(fx.quit.pending.load(Ordering::SeqCst));
        assert!(
            rem >= 1,
            "negative control: unscoped take stole guarded press"
        );
    });
}
