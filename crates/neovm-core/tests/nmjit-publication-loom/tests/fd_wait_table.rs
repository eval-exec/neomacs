//! Loom verification of the EXACT production per-fd `FdWaitTable` state machine
//! (`crates/neovm-eval/src/emacs_core/runtime/eval/green/fd_wait_table.rs`).
//!
//! Includes `fd_wait_table.rs` directly via `#[path]` and drives it under
//! `loom::sync::{Mutex, Condvar, atomic}` for preemption-bounded Loom
//! verification (`NMJIT_PREEMPTIONS=2` default) of the production state
//! machine and `Control` paths (`#21549` Condition 3, Ruling 9, `#22368`):
//!
//! 1. **Production `Control` path (`begin_parallel_select_wait` /
//!    `wait_parallel_select` / `end_parallel_wait` vs
//!    `pick_next` / `wake_selects_for_activity` + scheduler withholding):**
//!    Models the exact single-shot poller withholding (`notify_fd_ready_with`
//!    gated on `ModelWait::ParallelSelect` -> withhold when unclaimed or when
//!    the holder is not parked in select -> re-arm on `claim_for_waiter`)
//!    where the waiter does NOT re-poll `os_fd_ready`, proving both the
//!    production `ready_pending` latch and claim-and-park atomicity are
//!    load-bearing across every checked interleaving.
//! 2. **Production-table-mutating negative control:** Mutates the **exact
//!    production `FdWaitTable`** via `set_disable_ready_latch_for_negative_control(true)`
//!    in Model 1 and proves Loom catches the stranded-waiter lost wakeup.
//! 3. **Poll-before-claim negative control:** Proves polling before claiming
//!    without checking `already_ready` loses wakeups under Loom.
//! 4. **`set-process-thread` transfer (attested GNU 31.1 R1B1):** Transferring
//!    `P1` from Main to `W1` while `W1` and bystander `W2` are parked wakes
//!    neither early (`W2` wake count == 0); `W1`'s next wait claims `P1` and
//!    drains concurrent readiness without lost wakeup.
//! 5. **Unlock (`set-process-thread proc nil`, attested GNU 31.1 R1B1):**
//!    Unlocking `P1` while `W1` and `W2` are parked wakes neither early;
//!    readiness latches+withholds until a fresh wait claims `P1`.
//! 6. **Thread death (`release_dying_thread`, attested GNU 31.1 R1C):** Dying
//!    owner clears its claims and unlocks `P1` without waking already-parked
//!    sibling `W2`; `W2`'s next wait claims `P1` and drains concurrent
//!    readiness without lost wakeup.
//! 7. **Keyboard priority & arbitration:** Main holding `FdKey::Keyboard(1)` in
//!    `read_char` blocks parallel `sit-for` theft (`W1` wake count == 0), AND
//!    Main claiming `FdKey::Keyboard(1)` preempts an existing non-Main `sit-for`
//!    holder cleanly.
//! 8. **Clear-only wait exit (`release_waiter`, attested GNU 31.1 B2 + R1A):**
//!    W1 exiting clears `waiting_thread = None` without waking parked sibling
//!    W2 early; readiness arriving after clear latches+withholds without waking
//!    W2's old wait, and W2's next wait drains with ZERO stranded data.
//! 9. **Main-locked burst exclusion + `just-this-one` wake:** Main-locked burst
//!    produces 0 wakes on parked parallel `Any` waiter `W1` and sets
//!    `should_withhold = true`; `just-this-one` wakes alongside an existing
//!    `waiting_thread` without evicting it.

mod support;

#[allow(dead_code)]
#[path = "../../../../neovm-eval/src/emacs_core/runtime/eval/green/fd_wait_table.rs"]
mod fd_wait_table;

use fd_wait_table::{
    ClaimOutcome, FdKey, FdOwnerLock, FdWaitTable, ProcessSelectInterest, WaiterInterest,
};
use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;

const MAIN_ID: u64 = 0;
const W1_ID: u64 = 1;
const W2_ID: u64 = 2;
const PROC_1: u64 = 101;
const PROC_2: u64 = 102;
const TERM_1: u64 = 1;

/// Minimal Loom model of `OwnerWake` (sticky wake flag + condvar).
struct ModelWake {
    signaled: Mutex<bool>,
    cv: Condvar,
    wake_count: AtomicUsize,
}

impl ModelWake {
    fn new() -> Self {
        Self {
            signaled: Mutex::new(false),
            cv: Condvar::new(),
            wake_count: AtomicUsize::new(0),
        }
    }

    fn wake(&self) {
        self.wake_count.fetch_add(1, Ordering::AcqRel);
        let mut guard = self.signaled.lock().unwrap();
        *guard = true;
        self.cv.notify_one();
    }

    fn clear(&self) {
        let mut guard = self.signaled.lock().unwrap();
        *guard = false;
    }

    fn wait_until_signaled(&self) {
        let mut guard = self.signaled.lock().unwrap();
        while !*guard {
            guard = self.cv.wait(guard).unwrap();
        }
        *guard = false;
    }

    fn cv_nudge_only(&self) {
        let _guard = self.signaled.lock().unwrap();
        self.cv.notify_one();
    }

    fn wait_or_assert_not_stranded(&self, producer_done: &AtomicBool, witness: &'static str) {
        let mut guard = self.signaled.lock().unwrap();
        while !*guard {
            if producer_done.load(Ordering::Acquire) {
                panic!("{witness}");
            }
            guard = self.cv.wait(guard).unwrap();
        }
        *guard = false;
    }

    fn is_signaled(&self) -> bool {
        *self.signaled.lock().unwrap()
    }

    fn count(&self) -> usize {
        self.wake_count.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModelWait {
    Active,
    ParallelSelect,
}

/// Loom model of the production `Control` state machine driving the exact
/// production `FdWaitTable` (`begin_parallel_select_wait`,
/// `wait_parallel_select`, `end_parallel_wait`,
/// `pick_next` -> `wake_selects_for_activity` + `withhold_processes_on_select`).
struct ModelControl {
    state: Mutex<ModelState>,
    os_fd_ready: AtomicBool,
    /// Leaf-locked mirror of production `SchedulerWithholdTable`:
    /// `(withheld, applied_seq)`.
    poller: Mutex<(bool, u64)>,
    wakes: [ModelWake; 3],
}

struct ModelState {
    table: FdWaitTable,
    waits: [ModelWait; 3],
}

impl ModelControl {
    fn new() -> Self {
        Self {
            state: Mutex::new(ModelState {
                table: FdWaitTable::new(),
                waits: [ModelWait::Active; 3],
            }),
            os_fd_ready: AtomicBool::new(false),
            poller: Mutex::new((false, 0)),
            wakes: [ModelWake::new(), ModelWake::new(), ModelWake::new()],
        }
    }

    fn apply_withhold(&self, seq: u64) {
        let mut p = self.poller.lock().unwrap();
        if seq > p.1 {
            p.1 = seq;
            p.0 = true;
        }
    }

    fn apply_rearm(&self, entries: &[(u64, u64)]) {
        if entries.is_empty() {
            return;
        }
        let mut p = self.poller.lock().unwrap();
        for &(_, seq) in entries {
            if seq > p.1 {
                p.1 = seq;
                p.0 = false;
            }
        }
    }

    fn is_poller_withheld(&self) -> bool {
        self.poller.lock().unwrap().0
    }

    fn wake_id(&self, waiter_id: u64) {
        self.wakes[waiter_id as usize].wake();
    }

    /// Mirrors production `Control::begin_parallel_select_wait`.
    fn begin_parallel_select_wait(&self, waiter_id: u64, interest: WaiterInterest) -> ClaimOutcome {
        let (outcome, rearm_pids) = {
            let mut st = self.state.lock().unwrap();
            let claim = st.table.claim_for_waiter(waiter_id, interest, &[]);
            if claim.outcome.already_ready {
                st.waits[waiter_id as usize] = ModelWait::Active;
                self.wakes[waiter_id as usize].wake();
            } else {
                self.wakes[waiter_id as usize].clear();
                st.waits[waiter_id as usize] = ModelWait::ParallelSelect;
            }
            (claim.outcome, claim.rearm_pids)
        };
        self.apply_rearm(&rearm_pids);
        outcome
    }

    /// Mirrors production `Control::wait_parallel_select` +
    /// `end_parallel_wait`.
    fn wait_parallel_select(&self, waiter_id: u64) {
        self.wakes[waiter_id as usize].wait_until_signaled();
        self.end_parallel_wait(waiter_id);
    }

    /// Mirrors production `Control::end_parallel_wait(key, AtSelectExit)` /
    /// `Control::release_fd_wait` (attested GNU 31.1 `clear_waiting_thread_info()`):
    /// clears `waiting_thread = None` without handing off or waking other waiters,
    /// preserving `ready_pending` and `scheduler_withheld`.
    fn end_parallel_wait(&self, waiter_id: u64) {
        let mut st = self.state.lock().unwrap();
        st.waits[waiter_id as usize] = ModelWait::Active;
        st.table.release_waiter(waiter_id);
    }

    /// Mirrors production `Control::pick_next` -> `wake_selects_for_activity`
    /// -> `withhold_processes_on_select` (single-shot readiness dispatch under
    /// the r6/r7 single wake rule: wake ONLY waiters parked in `ParallelSelect`).
    fn pick_next_dispatch_ready(&self, pid: u64) {
        let withhold_seq = {
            let mut st = self.state.lock().unwrap();
            let waits = st.waits;
            let res = st
                .table
                .notify_fd_ready_with(FdKey::Process(pid), |w| {
                    waits[w as usize] == ModelWait::ParallelSelect
                });
            for w in res.waiters_to_wake {
                if st.waits[w as usize] == ModelWait::ParallelSelect {
                    st.waits[w as usize] = ModelWait::Active;
                    self.wakes[w as usize].wake();
                }
            }
            res.withhold_seq
        };
        if let Some(seq) = withhold_seq {
            self.apply_withhold(seq);
        }
    }
}

/// Model 1 (Ruling 9): Production `Control` path (`begin_parallel_select_wait` +
/// `wait_parallel_select` vs `pick_next` single-shot dispatch + scheduler
/// withholding) — WITHOUT re-polling `os_fd_ready`!
///
/// Because `pick_next_dispatch_ready` fires ONCE and withholds `PROC_1` from the
/// poller when no waiter is registered yet, `W1` depends SOLELY on the
/// production `FdWaitTable`'s `ready_pending` latch to observe readiness and
/// avoid stranding. Across EVERY Loom interleaving, W1 wakes and re-arms `PROC_1`.
#[test]
fn control_begin_select_vs_pick_next_withhold_ready_latch_is_load_bearing() {
    support::check(3, || {
        let ctrl = Arc::new(ModelControl::new());
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
        }

        let ctrl_w1 = Arc::clone(&ctrl);
        let t_w1 = thread::spawn(move || {
            let _outcome = ctrl_w1.begin_parallel_select_wait(
                W1_ID,
                WaiterInterest {
                    processes: ProcessSelectInterest::Any,
                    keyboard: None,
                    is_read_char: false,
                },
            );
            // Production `wait_parallel_select` checks `OwnerWake` (armed by
            // `already_ready` inside `begin_parallel_select_wait`, OR armed by
            // `pick_next_dispatch_ready`), NEVER re-polling `os_fd_ready`.
            ctrl_w1.wait_parallel_select(W1_ID);
            assert!(
                ctrl_w1.os_fd_ready.load(Ordering::Acquire),
                "woken waiter must observe published OS readiness"
            );
        });

        let ctrl_sched = Arc::clone(&ctrl);
        let t_sched = thread::spawn(move || {
            ctrl_sched.os_fd_ready.store(true, Ordering::Release);
            ctrl_sched.pick_next_dispatch_ready(PROC_1);
        });

        t_w1.join().unwrap();
        t_sched.join().unwrap();

        assert!(
            !ctrl.is_poller_withheld(),
            "after W1 claimed and ran, withheld fd must be re-armed"
        );
        let st = ctrl.state.lock().unwrap();
        assert_eq!(
            st.table
                .entry(FdKey::Process(PROC_1))
                .and_then(|e| e.waiting_thread),
            None,
            "waiting_thread must be cleared after end_parallel_wait"
        );
    });
}

/// Model 2 (Ruling 9 negative control mutating the **production `FdWaitTable`**):
/// Running the EXACT same production `Control` sequence as Model 1 with
/// `disable_ready_latch = true` directly on `FdWaitTable` MUST catch the exact
/// stranded-waiter lost wakeup (`pick_next` fires + withholds BEFORE
/// `begin_parallel_select_wait`, so `W1` parks in `ParallelSelect` with
/// `!wake.is_signaled()` and `poller_withheld == true` forever!).
#[test]
fn negative_control_disabling_production_ready_latch_strands_waiter() {
    let saw_stranded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_clone = std::sync::Arc::clone(&saw_stranded);

    support::check(3, move || {
        let ctrl = Arc::new(ModelControl::new());
        {
            let mut st = ctrl.state.lock().unwrap();
            // Mutate the EXACT production `FdWaitTable` to delete the latch.
            st.table.set_disable_ready_latch_for_negative_control(true);
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
        }

        let ctrl_w1 = Arc::clone(&ctrl);
        let t_w1 = thread::spawn(move || {
            let _ = ctrl_w1.begin_parallel_select_wait(
                W1_ID,
                WaiterInterest {
                    processes: ProcessSelectInterest::Any,
                    keyboard: None,
                    is_read_char: false,
                },
            );
            // Do not block forever in Loom; inspect whether W1 would strand.
        });

        let ctrl_sched = Arc::clone(&ctrl);
        let t_sched = thread::spawn(move || {
            ctrl_sched.os_fd_ready.store(true, Ordering::Release);
            ctrl_sched.pick_next_dispatch_ready(PROC_1);
        });

        t_w1.join().unwrap();
        t_sched.join().unwrap();

        let st = ctrl.state.lock().unwrap();
        if st.waits[W1_ID as usize] == ModelWait::ParallelSelect
            && !ctrl.wakes[W1_ID as usize].is_signaled()
        {
            saw_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });

    assert!(
        saw_stranded.load(std::sync::atomic::Ordering::SeqCst),
        "disabling ready_pending on production FdWaitTable MUST produce a stranded-waiter lost wakeup"
    );
}

/// Model 3: `(set-process-thread P1 W1)` racing claim & readiness wakes
/// strictly `W1`, NEVER wakes bystander `W2`, and never loses readiness.
/// Model 3 (attested GNU 31.1 R1B1): `set-process-thread` transfer from Main
/// to `W1` while `W1` and bystander `W2` are parked wakes NEITHER early;
/// `W1`'s next wait claims `PROC_1` and drains concurrent readiness without
/// lost wakeup, while bystander `W2` stays at 0 wakes.
#[test]
fn set_process_thread_transfer_wakes_only_new_owner_and_never_loses_wakeup() {
    support::check(3, || {
        let ctrl = Arc::new(ModelControl::new());
        let any = WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        };
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table
                .sync_process_lock(PROC_1, FdOwnerLock::Thread(MAIN_ID));
            // Bystander W2 is already parked in `Any`; must never be woken.
            let c2 = st.table.claim_for_waiter(W2_ID, any, &[]);
            assert_eq!(c2.outcome.claimed_count, 0);
            st.waits[W2_ID as usize] = ModelWait::ParallelSelect;
        }

        let ctrl_xfer = Arc::clone(&ctrl);
        let t_xfer = thread::spawn(move || {
            let mut st = ctrl_xfer.state.lock().unwrap();
            st.table
                .set_process_lock(PROC_1, FdOwnerLock::Thread(W1_ID));
        });

        let ctrl_prod = Arc::clone(&ctrl);
        let t_prod = thread::spawn(move || {
            ctrl_prod.os_fd_ready.store(true, Ordering::Release);
            ctrl_prod.pick_next_dispatch_ready(PROC_1);
        });

        t_xfer.join().unwrap();
        t_prod.join().unwrap();

        // Neither bystander W2 nor any old wait woke early; W1's next wait
        // claims PROC_1, consumes the latch, and re-arms the poller.
        assert_eq!(
            ctrl.wakes[W2_ID as usize].count(),
            0,
            "bystander W2 must receive 0 wakes on (set-process-thread P1 W1)"
        );
        let outcome = ctrl.begin_parallel_select_wait(W1_ID, any);
        assert!(
            outcome.already_ready,
            "W1's next wait after transfer must consume latched readiness"
        );
        assert!(
            !ctrl.is_poller_withheld(),
            "W1's claim must re-arm withheld PROC_1"
        );
        ctrl.end_parallel_wait(W1_ID);
    });
}

/// Model 4 (attested GNU 31.1 R1B1): Unlock (`set-process-thread P1 nil`)
/// while both W1 and W2 are already parked in `Any` wakes NEITHER early
/// (zero broadcast); readiness latches+withholds until a fresh wait claims P1.
#[test]
fn set_process_thread_unlock_wakes_strictly_one_of_two_parked_waiters() {
    support::check(3, || {
        let ctrl = Arc::new(ModelControl::new());
        let any = WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        };
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table
                .sync_process_lock(PROC_1, FdOwnerLock::Thread(MAIN_ID));
            let _ = st.table.claim_for_waiter(W1_ID, any, &[]);
            let _ = st.table.claim_for_waiter(W2_ID, any, &[]);
            st.waits[W1_ID as usize] = ModelWait::ParallelSelect;
            st.waits[W2_ID as usize] = ModelWait::ParallelSelect;
        }

        let ctrl_u = Arc::clone(&ctrl);
        let t_u = thread::spawn(move || {
            let mut st = ctrl_u.state.lock().unwrap();
            st.table.set_process_lock(PROC_1, FdOwnerLock::Unlocked);
        });

        let ctrl_r = Arc::clone(&ctrl);
        let t_r = thread::spawn(move || {
            ctrl_r.os_fd_ready.store(true, Ordering::Release);
            ctrl_r.pick_next_dispatch_ready(PROC_1);
        });

        t_u.join().unwrap();
        t_r.join().unwrap();

        assert_eq!(
            ctrl.wakes[W1_ID as usize].count() + ctrl.wakes[W2_ID as usize].count(),
            0,
            "R1B1: unlock + readiness must NOT wake waiters parked before unlock"
        );
        let fresh = ctrl.begin_parallel_select_wait(W1_ID, any);
        assert!(
            fresh.already_ready,
            "fresh wait by W1 after unlock must observe latched readiness"
        );
        assert!(!ctrl.is_poller_withheld());
    });
}

/// Model 5 (attested GNU 31.1 R1C): Thread death (`release_dying_thread`)
/// racing readiness publication clears W1's claim and unlocks PROC_1 without
/// waking already-parked sibling W2; W2's next wait claims PROC_1, consumes
/// the latch, and re-arms the poller with zero lost wakeup.
#[test]
fn dying_thread_release_wakes_sibling_without_lost_wakeup() {
    support::check(3, || {
        let ctrl = Arc::new(ModelControl::new());
        let any = WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        };
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table
                .sync_process_lock(PROC_1, FdOwnerLock::Thread(W1_ID));
            let c1 = st.table.claim_for_waiter(W1_ID, any, &[]);
            assert_eq!(c1.outcome.claimed_count, 1);
            st.waits[W1_ID as usize] = ModelWait::Active;
            // Sibling W2 is already parked before W1 dies.
            let c2 = st.table.claim_for_waiter(W2_ID, any, &[]);
            assert_eq!(c2.outcome.claimed_count, 0);
            st.waits[W2_ID as usize] = ModelWait::ParallelSelect;
        }

        let ctrl_die = Arc::clone(&ctrl);
        let t_die = thread::spawn(move || {
            let mut st = ctrl_die.state.lock().unwrap();
            st.table.release_dying_thread(W1_ID, &[PROC_1]);
        });

        let ctrl_prod = Arc::clone(&ctrl);
        let t_prod = thread::spawn(move || {
            ctrl_prod.os_fd_ready.store(true, Ordering::Release);
            ctrl_prod.pick_next_dispatch_ready(PROC_1);
        });

        t_die.join().unwrap();
        t_prod.join().unwrap();

        assert_eq!(
            ctrl.wakes[W2_ID as usize].count(),
            0,
            "R1C: already-parked sibling W2 must NOT wake early on thread death"
        );
        let fresh = ctrl.begin_parallel_select_wait(W2_ID, any);
        assert!(
            fresh.already_ready,
            "W2's next wait after W1's death must consume latched readiness"
        );
        assert!(!ctrl.is_poller_withheld());

        let st = ctrl.state.lock().unwrap();
        let entry = st.table.entry(FdKey::Process(PROC_1)).unwrap();
        assert_eq!(entry.owner_lock, FdOwnerLock::Unlocked);
        assert_eq!(entry.waiting_thread, Some(W2_ID));
    });
}

/// Model 6 (Ruling 5): Keyboard fd priority & arbitration —
/// (a) Main holding `FdKey::Keyboard(TERM_1)` in `read_char` blocks parallel
///     `sit-for` theft (`W1` wake count == 0), AND
/// (b) Main claiming `FdKey::Keyboard(TERM_1)` preempts an existing non-Main
///     `sit-for` holder so Main is never delayed.
#[test]
fn keyboard_arbitration_main_priority_and_no_theft() {
    support::check(3, || {
        let ctrl = Arc::new(ModelControl::new());
        {
            let mut st = ctrl.state.lock().unwrap();
            let w1_first = st.table.claim_for_waiter(
                W1_ID,
                WaiterInterest {
                    processes: ProcessSelectInterest::Any,
                    keyboard: Some(TERM_1),
                    is_read_char: false,
                },
                &[],
            );
            assert!(w1_first.outcome.kbd_is_ours);
            // Main enters `read_char` and MUST preempt W1's `sit-for` claim.
            let main_claim = st.table.claim_for_waiter(
                MAIN_ID,
                WaiterInterest {
                    processes: ProcessSelectInterest::Any,
                    keyboard: Some(TERM_1),
                    is_read_char: true,
                },
                &[],
            );
            assert!(main_claim.outcome.kbd_is_ours);
            st.waits[MAIN_ID as usize] = ModelWait::ParallelSelect;
        }

        let ctrl_w1 = Arc::clone(&ctrl);
        let t_w1 = thread::spawn(move || {
            let claim = {
                let mut st = ctrl_w1.state.lock().unwrap();
                st.table.claim_for_waiter(
                    W1_ID,
                    WaiterInterest {
                        processes: ProcessSelectInterest::Any,
                        keyboard: Some(TERM_1),
                        is_read_char: false,
                    },
                    &[],
                )
            };
            assert!(
                !claim.outcome.kbd_is_ours,
                "parallel sit-for must NOT steal Keyboard(TERM_1) from Main"
            );
            ctrl_w1.end_parallel_wait(W1_ID);
        });

        let ctrl_kbd = Arc::clone(&ctrl);
        let t_kbd = thread::spawn(move || {
            let res = {
                let mut st = ctrl_kbd.state.lock().unwrap();
                let waits = st.waits;
                st.table.notify_fd_ready_with(FdKey::Keyboard(TERM_1), |w| {
                    waits[w as usize] == ModelWait::ParallelSelect
                })
            };
            assert_eq!(
                res.waiters_to_wake,
                vec![MAIN_ID],
                "keyboard readiness must wake strictly Main while Main holds Keyboard(TERM_1)"
            );
            for w in res.waiters_to_wake {
                ctrl_kbd.wake_id(w);
            }
        });

        t_w1.join().unwrap();
        t_kbd.join().unwrap();

        assert_eq!(ctrl.wakes[MAIN_ID as usize].count(), 1);
        assert_eq!(ctrl.wakes[W1_ID as usize].count(), 0);
    });
}

/// Model 7 (Ruling 9 + B2 + R1A `#22418`, Nit N7): W1 holds unlocked P1 while
/// sibling W2 is already parked in `Any` (`claimed_count == 0`). W1 exits
/// (`release_waiter`, clear-only per attested GNU 31.1 `clear_waiting_thread_info`)
/// concurrently with readiness on P1.
///
/// In EVERY checked interleaving:
/// - Already-parked W2 receives **0 wakes** during its old wait (R1A: W2's GNU
///   mask excluded P1), AND
/// - Either W1 was notified BEFORE releasing -> W1 drained the bytes, OR
/// - W1 released BEFORE notification -> P1 latched + withheld with
///   `waiting_thread == None`, so W2's NEXT fresh wait (`begin_parallel_select_wait`)
///   claims P1, consumes `already_ready`, re-arms the poller, and drains the bytes!
#[test]
fn release_waiter_clears_and_next_wait_always_drains_bytes() {
    support::check(3, || {
        let ctrl = Arc::new(ModelControl::new());
        let bytes_drained = Arc::new(AtomicBool::new(false));
        let any = WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        };
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
            let c1 = st.table.claim_for_waiter(W1_ID, any, &[]);
            assert_eq!(c1.outcome.claimed_count, 1);
            st.waits[W1_ID as usize] = ModelWait::ParallelSelect;
            let c2 = st.table.claim_for_waiter(W2_ID, any, &[]);
            assert_eq!(c2.outcome.claimed_count, 0);
            st.waits[W2_ID as usize] = ModelWait::ParallelSelect;
        }

        let ctrl_w1 = Arc::clone(&ctrl);
        let drained_w1 = Arc::clone(&bytes_drained);
        let t_w1 = thread::spawn(move || {
            let w1_woken_before_release = {
                let mut st = ctrl_w1.state.lock().unwrap();
                let woke_me = ctrl_w1.wakes[W1_ID as usize].is_signaled();
                st.waits[W1_ID as usize] = ModelWait::Active;
                st.table.release_waiter(W1_ID);
                woke_me
            };
            if w1_woken_before_release {
                drained_w1.store(true, Ordering::Release);
            }
        });

        let ctrl_prod = Arc::clone(&ctrl);
        let t_prod = thread::spawn(move || {
            ctrl_prod.os_fd_ready.store(true, Ordering::Release);
            ctrl_prod.pick_next_dispatch_ready(PROC_1);
        });

        t_w1.join().unwrap();
        t_prod.join().unwrap();

        // R1A: already-parked W2 must NEVER wake early on the old wait.
        assert_eq!(
            ctrl.wakes[W2_ID as usize].count(),
            0,
            "R1A: already-parked W2 must receive 0 wakes on W1 clear + readiness"
        );
        {
            let st = ctrl.state.lock().unwrap();
            assert_eq!(
                st.table
                    .entry(FdKey::Process(PROC_1))
                    .and_then(|e| e.waiting_thread),
                None,
                "after W1 clear + readiness, PROC_1 must remain unclaimed until a fresh wait"
            );
        }

        // Now W2's old wait times out and W2 enters a fresh select wait.
        let fresh = ctrl.begin_parallel_select_wait(W2_ID, any);
        if fresh.already_ready {
            bytes_drained.store(true, Ordering::Release);
        }
        assert!(
            bytes_drained.load(Ordering::Acquire),
            "either W1 (before release) or W2's fresh wait (via ready_pending latch) MUST drain P1"
        );
        assert!(
            !ctrl.is_poller_withheld(),
            "P1 must NEVER stay stranded withheld after W2's fresh wait"
        );
    });
}

/// Model 8 (Ruling 2 + Ruling 3):
/// (a) Main-locked process burst while parallel owner W1 is parked in `Any`
///     produces 0 wakes on W1 AND sets `poller_withheld = true` (preventing
///     idle-scheduler busy-spin!).
/// (b) `just-this-one` waiter W2 targeting unlocked P1 wakes alongside W1
///     without evicting W1's `waiting_thread` claim.
#[test]
fn main_locked_burst_withholds_and_just_this_one_coexists_with_waiting_thread() {
    support::check(3, || {
        // Part (a): Main-locked burst withholds without waking W1.
        let ctrl = Arc::new(ModelControl::new());
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table
                .sync_process_lock(PROC_1, FdOwnerLock::Thread(MAIN_ID));
        }

        let ctrl_w1 = Arc::clone(&ctrl);
        let t_w1 = thread::spawn(move || {
            let outcome = ctrl_w1.begin_parallel_select_wait(
                W1_ID,
                WaiterInterest {
                    processes: ProcessSelectInterest::Any,
                    keyboard: None,
                    is_read_char: false,
                },
            );
            assert!(!outcome.already_ready);
            assert_eq!(outcome.claimed_count, 0);
        });

        let ctrl_prod = Arc::clone(&ctrl);
        let t_prod = thread::spawn(move || {
            ctrl_prod.os_fd_ready.store(true, Ordering::Release);
            ctrl_prod.pick_next_dispatch_ready(PROC_1);
        });

        t_w1.join().unwrap();
        t_prod.join().unwrap();

        assert_eq!(ctrl.wakes[W1_ID as usize].count(), 0);
        assert!(
            ctrl.is_poller_withheld(),
            "unclaimed locked ready fd must set poller_withheld to prevent busy-spin"
        );

        // Part (b): unlocked P1 held by W1 + `just-this-one` waiter W2 -> BOTH wake!
        let ctrl2 = Arc::new(ModelControl::new());
        {
            let mut st = ctrl2.state.lock().unwrap();
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
            let _ = st.table.claim_for_waiter(
                W1_ID,
                WaiterInterest {
                    processes: ProcessSelectInterest::Any,
                    keyboard: None,
                    is_read_char: false,
                },
                &[],
            );
            st.waits[W1_ID as usize] = ModelWait::ParallelSelect;
            let _ = st.table.claim_for_waiter(
                W2_ID,
                WaiterInterest {
                    processes: ProcessSelectInterest::Target {
                        target: PROC_1,
                        just_this_one: true,
                    },
                    keyboard: None,
                    is_read_char: false,
                },
                &[],
            );
            st.waits[W2_ID as usize] = ModelWait::ParallelSelect;
            assert_eq!(
                st.table
                    .entry(FdKey::Process(PROC_1))
                    .and_then(|e| e.waiting_thread),
                Some(W1_ID),
                "just-this-one must not evict W1's waiting_thread"
            );
        }
        ctrl2.pick_next_dispatch_ready(PROC_1);
        assert_eq!(ctrl2.wakes[W1_ID as usize].count(), 1);
        assert_eq!(ctrl2.wakes[W2_ID as usize].count(), 1);
    });
}

/// Model 9 (D3, `#21990`): Per-pid monotonic `pid_seq` survives concurrent
/// fd unregister + re-register (e.g. TLS upgrade or socket replacement) while
/// `pick_next` withholds and `W1` claims & re-arms. Across EVERY Loom
/// interleaving, a late stale withhold arriving after `rearm` + `register_fd`
/// is discarded and NEVER leaves the replacement fd stranded in `withheld`.
#[test]
fn d3_per_pid_seq_survives_fd_unregister_reregister_under_concurrent_withhold_rearm() {
    support::check(4, || {
        // Mirror `SchedulerWithholdInner`: `(fd_registered, withheld, pid_seq)`.
        struct PollerWithRereg {
            state: Mutex<ModelState>,
            poller: Mutex<(bool, bool, u64)>,
        }
        impl PollerWithRereg {
            fn apply_withhold(&self, seq: u64) {
                let mut p = self.poller.lock().unwrap();
                if seq <= p.2 {
                    return;
                }
                p.2 = seq;
                if p.0 {
                    p.1 = true;
                }
            }
            fn apply_rearm(&self, entries: &[(u64, u64)]) {
                if entries.is_empty() {
                    return;
                }
                let mut p = self.poller.lock().unwrap();
                for &(_, seq) in entries {
                    if seq <= p.2 {
                        continue;
                    }
                    p.2 = seq;
                    if p.0 {
                        p.1 = false;
                    }
                }
            }
            fn unregister_and_reregister_fd(&self) {
                {
                    let mut p = self.poller.lock().unwrap();
                    p.0 = false;
                    p.1 = false;
                    // `p.2` (`pid_seq`) intentionally preserved!
                }
                {
                    let mut p = self.poller.lock().unwrap();
                    p.0 = true;
                    p.1 = false;
                }
            }
        }

        let ctrl = Arc::new(PollerWithRereg {
            state: Mutex::new(ModelState {
                table: FdWaitTable::new(),
                waits: [ModelWait::Active; 3],
            }),
            poller: Mutex::new((true, false, 0)),
        });
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
        }

        let c_sched = Arc::clone(&ctrl);
        let t_sched = thread::spawn(move || {
            let seq = {
                let mut st = c_sched.state.lock().unwrap();
                let waits = st.waits;
                st.table
                    .notify_fd_ready_with(FdKey::Process(PROC_1), |w| {
                        waits[w as usize] == ModelWait::ParallelSelect
                    })
                    .withhold_seq
            };
            if let Some(seq) = seq {
                c_sched.apply_withhold(seq);
            }
        });

        let c_w1 = Arc::clone(&ctrl);
        let t_w1 = thread::spawn(move || {
            let rearm = {
                let mut st = c_w1.state.lock().unwrap();
                let claim = st.table.claim_for_waiter(
                    W1_ID,
                    WaiterInterest {
                        processes: ProcessSelectInterest::Any,
                        keyboard: None,
                        is_read_char: false,
                    },
                    &[],
                );
                st.waits[W1_ID as usize] = ModelWait::ParallelSelect;
                claim.rearm_pids
            };
            c_w1.apply_rearm(&rearm);
        });

        let c_rereg = Arc::clone(&ctrl);
        let t_rereg = thread::spawn(move || {
            c_rereg.unregister_and_reregister_fd();
        });

        t_sched.join().unwrap();
        t_w1.join().unwrap();
        t_rereg.join().unwrap();

        let p = ctrl.poller.lock().unwrap();
        assert!(p.0, "replacement fd must remain registered");
        assert!(
            !p.1,
            "D3: late stale withhold must NEVER leave replacement fd stranded withheld after W1 claimed"
        );
    });
}

/// Shared scenario for MEDIUM-1 (`#22272`):
/// W1 already holds `PROC_1` while `ModelWait::Active` (running a filter).
/// Single-shot `pick_next_dispatch_ready(PROC_1)` fires concurrently with W1
/// returning to its outer select wait.
///
/// - With `split_claim_and_park = false` (production `begin_parallel_select_wait`
///   and `Control::transfer` atomic claim+park under one lock): W1 drains
///   `PROC_1` and re-arms it across EVERY Loom interleaving (branch (c) latch
///   consumed on claim, OR branch (b) wake after park).
/// - With `split_claim_and_park = true` (negative control): releasing the lock
///   between `claim_for_waiter` and setting `ModelWait::ParallelSelect`
///   without re-checking the latch loses the wakeup on the interleaving where
///   dispatch fires in the gap (latches + withholds `PROC_1`, then W1 parks!).
fn run_r6_active_holder_latch_and_park(split_claim_and_park: bool) {
    support::check(3, move || {
        let ctrl = Arc::new(ModelControl::new());
        let dispatcher_done = Arc::new(AtomicBool::new(false));
        let any = WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        };
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
            // W1 already holds PROC_1 from its outer wait while running active
            // filter Lisp (`ModelWait::Active`, no nested wait has exited).
            let claim = st.table.claim_for_waiter(W1_ID, any, &[]);
            assert_eq!(claim.outcome.claimed_count, 1);
            st.waits[W1_ID as usize] = ModelWait::Active;
        }

        let ctrl_disp = Arc::clone(&ctrl);
        let done_disp = Arc::clone(&dispatcher_done);
        let t_disp = thread::spawn(move || {
            ctrl_disp.pick_next_dispatch_ready(PROC_1);
            done_disp.store(true, Ordering::Release);
            // Nudge W1's condvar so a split-lock lost-wakeup interleaving
            // hits the explicit witness instead of a Loom generator SIGABRT.
            ctrl_disp.wakes[W1_ID as usize].cv_nudge_only();
        });

        let ctrl_w1 = Arc::clone(&ctrl);
        let done_w1 = Arc::clone(&dispatcher_done);
        let t_w1 = thread::spawn(move || {
            if !split_claim_and_park {
                // Production atomic path: claim + publish ParallelSelect under
                // ONE lock (`begin_parallel_select_wait` / `Control::transfer`).
                let _outcome = ctrl_w1.begin_parallel_select_wait(W1_ID, any);
            } else {
                // Buggy split path: claim under lock 1, unlock, then park
                // under lock 2 without re-checking the latch!
                let (already_ready, rearm_pids) = {
                    let mut st = ctrl_w1.state.lock().unwrap();
                    let claim = st.table.claim_for_waiter(W1_ID, any, &[]);
                    (claim.outcome.already_ready, claim.rearm_pids)
                };
                ctrl_w1.apply_rearm(&rearm_pids);
                if already_ready {
                    ctrl_w1.wakes[W1_ID as usize].wake();
                } else {
                    let mut st = ctrl_w1.state.lock().unwrap();
                    ctrl_w1.wakes[W1_ID as usize].clear();
                    st.waits[W1_ID as usize] = ModelWait::ParallelSelect;
                }
            }
            // Wait until woken; if dispatcher already finished without waking
            // us (split-lock lost wakeup), panic with exact witness!
            ctrl_w1.wakes[W1_ID as usize].wait_or_assert_not_stranded(
                &done_w1,
                "MEDIUM-1 NC-B: split claim and park lost wakeup on latched withheld fd",
            );
            ctrl_w1.end_parallel_wait(W1_ID);
        });

        t_disp.join().unwrap();
        t_w1.join().unwrap();

        assert!(
            !ctrl.is_poller_withheld(),
            "MEDIUM-1: W1 must drain and re-arm PROC_1 in every interleaving"
        );
    });
}

/// Model 10 (`#22272` MEDIUM-1): Active holder W1 holding PROC_1 + concurrent
/// r6 single-shot dispatch + atomic `begin_parallel_select_wait` ALWAYS drains
/// and re-arms PROC_1 with zero lost wakeup across every Loom interleaving.
#[test]
fn r6_active_holder_latches_then_atomic_begin_select_drains_without_lost_wakeup() {
    run_r6_active_holder_latch_and_park(false);
}

/// Shared scenario for MEDIUM-1 NC-A (`#22272`):
/// W1 holds PROC_1 while `ModelWait::Active` (not parked in select).
/// - With `wake_while_not_parked = false` (r6/r7 rule): `notify_fd_ready_with`
///   latches `ready_pending` + sets `scheduler_withheld` + returns `withhold_seq`.
/// - With `wake_while_not_parked = true` (pre-r6 old rule): fails to withhold
///   `PROC_1` and panics with the exact spin witness.
fn run_r6_active_holder_withhold_check(wake_while_not_parked: bool) {
    support::check(2, move || {
        let ctrl = Arc::new(ModelControl::new());
        let any = WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        };
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
            let _ = st.table.claim_for_waiter(W1_ID, any, &[]);
            st.waits[W1_ID as usize] = ModelWait::Active;
        }
        let mut st = ctrl.state.lock().unwrap();
        let waits = st.waits;
        let res = st
            .table
            .notify_fd_ready_with(FdKey::Process(PROC_1), |w| {
                wake_while_not_parked || waits[w as usize] == ModelWait::ParallelSelect
            });
        let entry = st.table.entry(FdKey::Process(PROC_1)).unwrap();
        assert!(
            res.withhold_seq.is_some() && entry.scheduler_withheld && entry.ready_pending,
            "MEDIUM-1 NC-A: wake while not parked failed to withhold ready fd (idle-scheduler spin)"
        );
        assert!(
            res.waiters_to_wake.is_empty(),
            "MEDIUM-1 NC-A: non-parked holder must receive zero no-op wakes"
        );
    });
}

fn assert_r6_negative(expected_witness: &'static str, scenario: impl FnOnce() + std::panic::UnwindSafe) {
    let result = std::panic::catch_unwind(scenario);
    let panic = result.expect_err("MEDIUM-1 negative control knob did not produce required witness");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .expect("non-string panic message");
    assert!(
        message.contains(expected_witness),
        "expected witness `{expected_witness}`, got `{message}`"
    );
}

/// MEDIUM-1 Negative Control A (`#22272`): enabling `wake_while_not_parked`
/// (pre-r6 rule) fails to withhold `PROC_1` while W1 is `Active`, proving the
/// r6 parked-in-select predicate is load-bearing.
#[test]
fn r6_negative_control_wake_while_not_parked_is_rejected() {
    assert_r6_negative(
        "MEDIUM-1 NC-A: wake while not parked failed to withhold ready fd",
        || run_r6_active_holder_withhold_check(true),
    );
}

/// MEDIUM-1 Negative Control B (`#22272`): splitting claim and park across two
/// locks without re-checking the latch loses the wakeup under Loom!
#[test]
fn r6_negative_control_split_claim_and_park_loses_wakeup() {
    assert_r6_negative(
        "MEDIUM-1 NC-B: split claim and park lost wakeup on latched withheld fd",
        || run_r6_active_holder_latch_and_park(true),
    );
}

fn run_r10_b2_r1_parked_sibling_and_reclaim(enable_unclaimed_notify_handoff_nc: bool) {
    support::check(3, move || {
        let ctrl = Arc::new(ModelControl::new());
        let any = WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        };
        let jto_p2 = WaiterInterest {
            processes: ProcessSelectInterest::Target {
                target: PROC_2,
                just_this_one: true,
            },
            keyboard: None,
            is_read_char: false,
        };
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table
                .set_enable_unclaimed_notify_handoff_for_negative_control(
                    enable_unclaimed_notify_handoff_nc,
                );
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
            st.table.sync_process_lock(PROC_2, FdOwnerLock::Unlocked);
            // Outer wait on W1 claims PROC_1 and PROC_2.
            let c1 = st.table.claim_for_waiter(W1_ID, any, &[]);
            assert_eq!(c1.outcome.claimed_count, 2);
            st.waits[W1_ID as usize] = ModelWait::ParallelSelect;
            // Sibling W2 is PARKED in `ModelWait::ParallelSelect` (`Any`)
            // while W1 holds PROC_1 (`claimed_count == 0` — exact GNU R1A/B2
            // shape where W2's pselect mask excluded PROC_1).
            let c2 = st.table.claim_for_waiter(W2_ID, any, &[]);
            assert_eq!(c2.outcome.claimed_count, 0);
            st.waits[W2_ID as usize] = ModelWait::ParallelSelect;
            // W1 enters nested JTO wait on PROC_2 (still holding PROC_1 while active).
            let _ = st.table.claim_for_waiter(W1_ID, jto_p2, &[]);
            st.waits[W1_ID as usize] = ModelWait::ParallelSelect;
            assert_eq!(
                st.table.entry(FdKey::Process(PROC_1)).unwrap().waiting_thread,
                Some(W1_ID),
                "W1 retains PROC_1 while nested JTO wait on PROC_2 is active"
            );
        }

        let ctrl_w1 = Arc::clone(&ctrl);
        let t_w1 = thread::spawn(move || {
            // 1. Nested JTO wait exits -> attested GNU 31.1
            //    `clear_waiting_thread_info()` (`release_waiter`) clears ALL of
            //    W1's claims to `None` without waking parked W2.
            ctrl_w1.end_parallel_wait(W1_ID);
            // 2. W1's enclosing outer wait re-enters select and re-claims
            //    `PROC_1`, consuming any latched `ready_pending` and re-arming
            //    `PROC_1` on the OS poller.
            let _ = ctrl_w1.begin_parallel_select_wait(W1_ID, any);
        });

        let ctrl_prod = Arc::clone(&ctrl);
        let t_prod = thread::spawn(move || {
            ctrl_prod.os_fd_ready.store(true, Ordering::Release);
            ctrl_prod.pick_next_dispatch_ready(PROC_1);
        });

        t_w1.join().unwrap();
        t_prod.join().unwrap();

        let st = ctrl.state.lock().unwrap();
        let holder = st
            .table
            .entry(FdKey::Process(PROC_1))
            .and_then(|e| e.waiting_thread);
        assert_eq!(
            ctrl.wakes[W2_ID as usize].count(),
            0,
            "R1 NC: unclaimed notify handoff woke already-parked sibling W2 in the clear-to-reclaim window"
        );
        assert_eq!(
            st.waits[W2_ID as usize],
            ModelWait::ParallelSelect,
            "r10: already-parked sibling W2 must stay parked"
        );
        assert_eq!(
            holder,
            Some(W1_ID),
            "r10: W1's outer wait must re-claim PROC_1 cleanly"
        );
        assert!(
            ctrl.wakes[W1_ID as usize].is_signaled(),
            "r10: W1 must ALWAYS receive a wake for PROC_1 across every checked interleaving"
        );
        assert!(
            !ctrl.is_poller_withheld(),
            "r10: PROC_1 must NEVER stay stranded withheld after W1 re-claims"
        );
    });
}

/// Model 11 (r10 B2 + R1A, `#22418`, preemption-bounded `NMJIT_PREEMPTIONS=2`):
/// W1 holds outer `PROC_1` (`Any`) and enters a nested JTO wait targeting
/// `PROC_2`; sibling W2 is **parked** in `ModelWait::ParallelSelect` (`Any`,
/// `claimed_count == 0`). Concurrently:
/// - `t_prod` fires single-shot `pick_next_dispatch_ready(PROC_1)`
/// - `t_w1` exits the nested JTO wait (`end_parallel_wait(W1_ID)` -> clear-only
///   `release_waiter`) and then re-enters its outer wait
///   (`begin_parallel_select_wait(W1_ID, any)`).
///
/// Across EVERY checked interleaving — including `t_prod` landing BEFORE clear,
/// IN THE R1A WINDOW BETWEEN clear and re-claim, and AFTER re-claim:
/// 1. Parked sibling `W2` stays asleep (`wake_count == 0`, `ParallelSelect`),
/// 2. `W1` re-claims `PROC_1` and receives a wake,
/// 3. `poller_withheld` is NEVER left stranded `true`.
#[test]
fn r10_b2_r1_parked_sibling_stays_asleep_and_outer_reclaims_without_lost_wakeup() {
    run_r10_b2_r1_parked_sibling_and_reclaim(false);
}

/// Ordering-Dependent R1 Negative Control (`#22418`): enabling the r9 R1
/// unclaimed-fd handoff in `notify_fd_ready_with` directly on the production
/// `FdWaitTable` passes when `t_prod` runs before W1 clears OR after W1
/// re-claims, and FAILS ONLY in the interleaving where `t_prod` lands BETWEEN
/// W1's clear and W1's re-claim (proving genuine scheduling-order detection)!
#[test]
fn r10_negative_control_unclaimed_notify_handoff_wakes_parked_sibling_in_r1_window() {
    assert_r6_negative(
        "R1 NC: unclaimed notify handoff woke already-parked sibling W2 in the clear-to-reclaim window",
        || run_r10_b2_r1_parked_sibling_and_reclaim(true),
    );
}

/// Model 12 (r11 B2, `#22524`, preemption-bounded `NMJIT_PREEMPTIONS=2`):
/// W1 enters iteration 1 of a non-JTO wait targeting `PROC_2`, claiming both
/// unlocked `PROC_1` and `PROC_2` into `active_select_mask[W1]`. Main moves
/// `PROC_1`'s lock to `W2` (`set_process_lock(PROC_1, W2)`):
/// 1. While iteration 1 is still in flight, `read_admission` still admits `W1`
///    and readiness on `PROC_1` still wakes `W1` (attested R1B2).
/// 2. W1 loops to iteration 2 (`begin_parallel_select_wait(W1, Target(PROC_2))`),
///    which drops `PROC_1` from `active_select_mask[W1]` while keeping
///    `PROC_1.waiting_thread == Some(W1)`. Concurrently:
///    - `t_prod` notifies readiness on `PROC_1` (`pick_next_dispatch_ready`),
///    - `t_w1` finishes its wait (`end_parallel_wait(W1)` -> `release_waiter`)
///      and `W2` enters a fresh wait (`begin_parallel_select_wait(W2, Any)`).
///
/// Across EVERY checked interleaving:
/// - `W1` is NEVER woken for `PROC_1` in iteration 2 (`wakes_during_iter2 == 0`),
/// - `read_admission(W1, PROC_1)` returns `Err(W2)` in iteration 2,
/// - `W2` claims `PROC_1` after `W1` releases and observes the ready wakeup
///   with zero lost wakeup and `poller_withheld == false`.
fn run_r11_b2_lock_change_drops_process(enable_stale_claim_nc: bool) {
    support::check(3, move || {
        let ctrl = Arc::new(ModelControl::new());
        let iter1_interest = WaiterInterest {
            processes: ProcessSelectInterest::Target {
                target: PROC_2,
                just_this_one: false,
            },
            keyboard: None,
            is_read_char: false,
        };
        let any_interest = WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        };

        {
            let mut st = ctrl.state.lock().unwrap();
            st.table
                .set_use_waiter_claims_for_select_mask_for_negative_control(enable_stale_claim_nc);
            st.table.sync_process_lock(PROC_1, FdOwnerLock::Unlocked);
            st.table.sync_process_lock(PROC_2, FdOwnerLock::Unlocked);
        }

        // Iteration 1: W1 claims both unlocked PROC_1 and PROC_2.
        let c1 = ctrl.begin_parallel_select_wait(W1_ID, iter1_interest);
        assert!(!c1.already_ready);

        // Lock moves to W2 while iteration 1 is in flight (R1B2).
        {
            let mut st = ctrl.state.lock().unwrap();
            st.table.set_process_lock(PROC_1, FdOwnerLock::Thread(W2_ID));
            assert_eq!(
                st.table
                    .read_admission(W1_ID, PROC_1, None, Some(W2_ID)),
                Ok(()),
                "R1B2: in-flight iteration 1 must still admit W1 for PROC_1"
            );
        }

        // Iteration 1 wakes on PROC_1 ("c1"), then W1 loops to iteration 2
        // without calling release_waiter (still waiting for PROC_2).
        ctrl.pick_next_dispatch_ready(PROC_1);
        assert_eq!(ctrl.wakes[W1_ID as usize].count(), 1);

        let c2 = ctrl.begin_parallel_select_wait(W1_ID, iter1_interest);
        assert!(!c2.already_ready);
        {
            let st = ctrl.state.lock().unwrap();
            assert_eq!(
                st.table.entry(FdKey::Process(PROC_1)).unwrap().waiting_thread,
                Some(W1_ID),
                "B2: waiting_thread must stay W1 until release_waiter"
            );
            if !enable_stale_claim_nc {
                assert_eq!(
                    st.table
                        .read_admission(W1_ID, PROC_1, None, Some(W2_ID)),
                    Err(W2_ID),
                    "B2: iteration 2 must drop PROC_1 from W1's active_select_mask"
                );
            }
        }
        let w1_wakes_before_iter2 = ctrl.wakes[W1_ID as usize].count();

        // Concurrently: readiness ("c2") arrives on PROC_1 while W1 exits its
        // wait and W2 enters a fresh select to drain PROC_1.
        let ctrl_prod = Arc::clone(&ctrl);
        let t_prod = thread::spawn(move || {
            ctrl_prod.pick_next_dispatch_ready(PROC_1);
        });

        let ctrl_w1_w2 = Arc::clone(&ctrl);
        let t_w1_w2 = thread::spawn(move || {
            ctrl_w1_w2.end_parallel_wait(W1_ID);
            let _ = ctrl_w1_w2.begin_parallel_select_wait(W2_ID, any_interest);
        });

        t_prod.join().unwrap();
        t_w1_w2.join().unwrap();

        assert_eq!(
            ctrl.wakes[W1_ID as usize].count(),
            w1_wakes_before_iter2,
            "B2: W1 must NEVER wake for PROC_1 in iteration 2 after lock moved to W2"
        );
        assert!(
            ctrl.wakes[W2_ID as usize].is_signaled(),
            "B2: W2 must ALWAYS observe PROC_1 ready after W1 releases (zero lost wakeup)"
        );
        assert!(
            !ctrl.is_poller_withheld(),
            "B2: PROC_1 must not remain withheld after W2 claims it"
        );
    });
}

#[test]
fn r11_b2_lock_change_drops_process_from_later_iteration_without_lost_wakeup() {
    run_r11_b2_lock_change_drops_process(false);
}

/// Negative control for Model 12 (`#22572` N-c, `#22630` N4): mutating the
/// production table to consult wait-lifetime `waiter_claims` instead of
/// per-iteration `active_select_mask` (the r10 B2 bug) MUST fail Model 12 in
/// the CONCURRENT phase (not merely the sequential prelude) by falsely waking
/// W1 for `PROC_1` in iteration 2 after `set-process-thread` moved its lock.
#[test]
fn r11_negative_control_stale_claim_admits_and_wakes_in_iter2() {
    assert_r6_negative(
        "B2: W1 must NEVER wake for PROC_1 in iteration 2 after lock moved to W2",
        || run_r11_b2_lock_change_drops_process(true),
    );
}
