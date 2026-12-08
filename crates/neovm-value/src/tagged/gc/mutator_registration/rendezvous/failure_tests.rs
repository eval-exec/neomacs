#![forbid(unsafe_code)]

use super::fixture_helpers::*;
use super::*;

pub(crate) fn completion_requires_trace_and_every_explicit_reader_finish() {
    super::run_rooted_mapping_row("completion_requires_trace_and_every_explicit_reader_finish");
}
pub(crate) fn stale_registration_exhaustion_and_frozen_removal_refuse_before_trace() {
    super::run_rooted_mapping_row(
        "stale_registration_exhaustion_and_frozen_removal_refuse_before_trace",
    );
}
pub(crate) fn forgotten_reader_refuses_resume_and_retains_roots() {
    super::run_rooted_mapping_row("forgotten_reader_refuses_resume_and_retains_roots");
}
pub(crate) fn unfinished_reader_drop_refuses_resume_and_retains_roots() {
    super::run_rooted_mapping_row("unfinished_reader_drop_refuses_resume_and_retains_roots");
}
pub(crate) fn external_poison_between_predicate_and_wait_is_event_driven() {
    super::run_rooted_mapping_row("external_poison_between_predicate_and_wait_is_event_driven");
}
pub(crate) fn lost_poison_notification_between_predicate_and_wait_fails_closed() {
    super::run_rooted_mapping_row(
        "lost_poison_notification_between_predicate_and_wait_fails_closed",
    );
}

fn abandoned_reader_case_body<K: EraKeeper + std::fmt::Debug + 'static>(
    forget: bool,
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(704, 1)
            .unwrap()
            .activate(era.heap_identity(), 704)
            .unwrap();
        let key = owner.key();
        let entry = owner.entry();
        owner.enter_native(&roots[..1]).unwrap();
        let mut stopped = era.stop().unwrap();
        stopped
            .trace(|guard, _| {
                guard.with_root_reader(key, |reader| {
                    let mut words = Vec::new();
                    reader.append_words(&mut words);
                    assert_eq!(words.len(), 1);
                    if forget {
                        std::mem::forget(reader);
                    } else {
                        drop(reader);
                    }
                })?;
                Ok(())
            })
            .unwrap();
        let failure = stopped.complete().unwrap_err();
        assert_eq!(failure.reason, RendezvousError::Readers);
        assert!(entry.state.lock().unwrap().roots.is_some());
        assert!(entry.state.lock().unwrap().image.is_some());
        drop(failure);
        drop(owner);
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn trace_callback_error_poison_is_visible_before_guard_drop_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(701, 1)
            .unwrap()
            .activate(era.heap_identity(), 701)
            .unwrap();
        owner.enter_native(&roots[..1]).unwrap();
        let rv = era.rendezvous();
        let mut stopped = era.stop().unwrap();
        assert_eq!(
            stopped.trace::<()>(|_, _| Err(RendezvousError::Root)),
            Err(RendezvousError::Root)
        );
        assert_eq!(rv.request(), Err(RendezvousError::Poisoned));
        drop(stopped);
        drop(owner);
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn trace_callback_panic_poison_retains_published_images_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(702, 1)
            .unwrap()
            .activate(era.heap_identity(), 702)
            .unwrap();
        let entry = owner.entry();
        owner.enter_native(&roots[..1]).unwrap();
        let rv = era.rendezvous();
        let mut stopped = era.stop().unwrap();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = stopped.trace::<()>(|_, _| panic!("synthetic trace panic"));
        }))
        .unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"synthetic trace panic"));
        assert_eq!(rv.request(), Err(RendezvousError::Poisoned));
        assert!(entry.state.lock().unwrap().image.is_some());
        assert!(entry.state.lock().unwrap().roots.is_some());
        drop(stopped);
        drop(owner);
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn dropped_stopped_guard_wakes_owner_waiting_for_completion_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, roots| {
        let heap = era.heap_identity();
        let permit = era.register(703, 1).unwrap();
        let input = vec![roots[0].clone()];
        let rv = era.rendezvous();
        thread::scope(|scope| {
            let _poison = PoisonOnUnwind(era.registry());
            let (ready_tx, ready_rx) = mpsc::channel();
            let (ack_tx, ack_rx) = mpsc::channel();
            let worker = scope.spawn(move || {
                let mut owner = activate(permit, heap, 703);
                ready_tx.send(()).unwrap();
                let epoch = retry(|| owner.wait_request());
                retry(|| owner.acknowledge(epoch, &input));
                ack_tx.send(()).unwrap();
                assert!(matches!(
                    owner.begin_restore_retry(false),
                    Err(RendezvousError::Poisoned)
                ));
            });
            receive(&ready_rx);
            retry(|| rv.request());
            receive(&ack_rx);
            drop(retry(|| era.stop()));
            worker.join().unwrap();
        });
        assert_eq!(rv.request(), Err(RendezvousError::Poisoned));
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn unfinished_reader_drop_refuses_resume_and_retains_roots_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    abandoned_reader_case_body(false, rooted_era);
}

pub(crate) fn forgotten_reader_refuses_resume_and_retains_roots_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    abandoned_reader_case_body(true, rooted_era);
}

pub(crate) fn completion_requires_trace_and_every_explicit_reader_finish_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(705, 1)
            .unwrap()
            .activate(era.heap_identity(), 705)
            .unwrap();
        let key = owner.key();
        owner.enter_native(&roots[..1]).unwrap();
        let stopped = era.stop().unwrap();
        let failure = stopped.complete().unwrap_err();
        assert_eq!(failure.reason, RendezvousError::Publication);
        let mut stopped = failure.into_stopped();
        stopped
            .trace(|guard, _| {
                for _ in 0..2 {
                    assert_eq!(read_words(guard, key).len(), 1);
                }
                Ok(())
            })
            .unwrap();
        {
            let mut gate = era.registry().lock().unwrap();
            gate.rendezvous.active_readers = 2;
        }
        let failure = stopped.complete().unwrap_err();
        assert_eq!(failure.reason, RendezvousError::Readers);
        let stopped = failure.into_stopped();
        era.registry().lock().unwrap().rendezvous.active_readers = 1;
        let failure = stopped.complete().unwrap_err();
        assert_eq!(failure.reason, RendezvousError::Readers);
        era.registry().lock().unwrap().rendezvous.active_readers = 0;
        failure.into_stopped().complete().unwrap();
        owner.leave_native().unwrap();
        owner.retire_rooted(&roots[..1]).unwrap();
        finish_era(era);
    });
}

pub(crate) fn reader_callback_reentry_refuses_run_access_without_waiting_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(706, 1)
            .unwrap()
            .activate(era.heap_identity(), 706)
            .unwrap();
        let key = owner.key();
        owner.enter_native(&roots[..1]).unwrap();
        let mut stopped = era.stop().unwrap();
        stopped
            .trace(|guard, _| {
                guard.with_root_reader(key, |reader| {
                    assert!(matches!(owner.run_access(), Err(RegistrationError::Busy)));
                    reader.finish().unwrap();
                })?;
                Ok(())
            })
            .unwrap();
        stopped.complete().unwrap();
        owner.leave_native().unwrap();
        owner.retire_rooted(&roots[..1]).unwrap();
        finish_era(era);
    });
}

pub(crate) fn lost_poison_notification_between_predicate_and_wait_fails_closed_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, _roots| {
        let registry = era.registry();
        let gate = registry.lock().unwrap();
        assert!(!registry.park.poisoned.load(Ordering::Acquire));
        // Model the exact gap AFTER wait's initial check, BEFORE CV wait:
        // same-thread poison recognizes the held gate; wait rechecks it.
        registry.poison();
        registry.park.wake.notify_all();
        assert!(matches!(
            wait_after_poison_check(registry, gate),
            Err(RendezvousError::Poisoned)
        ));
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn external_poison_between_predicate_and_wait_is_event_driven_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    mutator_era: MutatorEraFn<K>,
) {
    mutator_era(0, &mut |era| {
        let registry = era.registry();
        std::thread::scope(|scope| {
            let gate = registry.lock().unwrap();
            assert!(!registry.park.poisoned.load(Ordering::Acquire));
            let (attempted, ready) = std::sync::mpsc::channel();
            let poisoner = scope.spawn(move || {
                assert!(matches!(
                    registry.gate.state.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                ));
                attempted.send(()).unwrap();
                registry.poison(); // blocks until atomic Condvar release
            });
            ready
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            assert!(matches!(
                wait_after_poison_check(registry, gate),
                Err(RendezvousError::Poisoned)
            ));
            poisoner.join().unwrap();
            assert_eq!(registry.gate.gate_owner.load(Ordering::Acquire), 0);
        });
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn mutex_unwind_recovers_guard_before_publishing_terminal_poison_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    mutator_era: MutatorEraFn<K>,
) {
    mutator_era(0, &mut |era| {
        let registry = era.registry();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _gate = registry.lock().unwrap();
            panic!("forced registry gate unwind");
        }));
        assert!(panic.is_err());
        assert_eq!(registry.gate.gate_owner.load(Ordering::Acquire), 0);
        assert!(matches!(registry.lock(), Err(RegistrationError::Poisoned)));
        assert!(registry.park.poisoned.load(Ordering::Acquire));
        assert_eq!(registry.gate.gate_owner.load(Ordering::Acquire), 0);
        // Both the external blocking path and recovered try-lock path are safe.
        registry.poison();
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn condvar_reacquire_recovers_poisoned_guard_without_recursive_lock_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    mutator_era: MutatorEraFn<K>,
) {
    mutator_era(0, &mut |era| {
        let registry = era.registry();
        std::thread::scope(|scope| {
            let gate = registry.lock().unwrap();
            let poisoner = scope.spawn(move || {
                let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _gate = loop {
                        match registry.lock() {
                            Ok(guard) => break guard,
                            Err(RegistrationError::Busy) => std::thread::yield_now(),
                            Err(error) => panic!("unexpected lock failure: {error:?}"),
                        }
                    };
                    panic!("forced condvar mutex unwind");
                }));
                assert!(panic.is_err());
                registry.poison(); // recovers real poisoned mutex and notifies
            });
            assert!(matches!(
                wait_after_poison_check(registry, gate),
                Err(RendezvousError::Poisoned)
            ));
            poisoner.join().unwrap();
            assert_eq!(registry.gate.gate_owner.load(Ordering::Acquire), 0);
        });
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn stale_registration_exhaustion_and_frozen_removal_refuse_before_trace_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(707, 1)
            .unwrap()
            .activate(era.heap_identity(), 707)
            .unwrap();
        let key = owner.key();
        let entry = owner.entry();
        let epoch = active(era.rendezvous().request().unwrap());
        entry.state.lock().unwrap().publication_generation = u64::MAX;
        assert_eq!(
            owner.acknowledge(epoch, &roots[..1]),
            Err(RendezvousError::Generation)
        );
        assert_eq!(entry.state.lock().unwrap().rendezvous.mode, Mode::Running);
        entry.state.lock().unwrap().publication_generation = 0;
        owner.acknowledge(epoch, &roots[..1]).unwrap();
        entry.state.lock().unwrap().rendezvous.mode = Mode::Retired;
        assert!(matches!(era.try_stop(), Err(RendezvousError::Identity)));
        entry.state.lock().unwrap().rendezvous.mode = Mode::Stopped;
        {
            let gate = era.registry().lock().unwrap();
            let mut stale = key;
            stale.generation = NonZeroU64::new(key.generation.get() + 1).unwrap();
            assert!(matches!(
                era.registry().validate(&gate, stale),
                Err(RegistrationError::StaleRegistration)
            ));
        }
        let mut stopped = era.stop().unwrap();
        trace_owners(&mut stopped, &[key]);
        stopped.complete().unwrap();
        owner.begin_restore(false).unwrap().apply().unwrap();
        owner.retire_rooted(&roots[..1]).unwrap();
        finish_era(era);
    });
}

pub(crate) fn forgotten_run_access_blocks_finish_and_ack_then_owner_drop_poisons_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, _roots| {
        let mut owner = era
            .register(709, 1)
            .unwrap()
            .activate(era.heap_identity(), 709)
            .unwrap();
        std::mem::forget(owner.run_access().unwrap());
        // The compiler forbids moving an era while a live owner is borrowed.
        // Forget the owner as well to exercise the retained runtime obligation.
        std::mem::forget(owner);
        let registry = Arc::clone(era.core.registry.as_ref().unwrap());
        let failure = era.finish().unwrap_err();
        assert_eq!(failure.reason, RegistrationError::OutstandingLoan);
        drop(failure);
        assert!(registry.park.poisoned.load(Ordering::Acquire));
    });
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(710, 1)
            .unwrap()
            .activate(era.heap_identity(), 710)
            .unwrap();
        let entry = owner.entry();
        std::mem::forget(owner.run_access().unwrap());
        let rv = era.rendezvous();
        let epoch = active(rv.request().unwrap());
        assert_eq!(
            owner.acknowledge(epoch, &roots[..1]),
            Err(RendezvousError::Loan)
        );
        assert!(entry.admitted());
        assert_eq!(entry.state.lock().unwrap().rendezvous.mode, Mode::Running);
        assert!(era.try_stop().unwrap().is_none());
        drop(owner);
        assert_eq!(rv.request(), Err(RendezvousError::Poisoned));
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

pub(crate) fn legacy_epoch_only_publication_and_restore_cannot_bypass_rooted_rendezvous_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(711, 1)
            .unwrap()
            .activate(era.heap_identity(), 711)
            .unwrap();
        let key = owner.key();
        let epoch = active(era.rendezvous().request().unwrap());
        assert_eq!(
            owner.begin_publication(epoch).unwrap().publish(),
            Err(RegistrationError::Busy)
        );
        owner.acknowledge(epoch, &roots[..1]).unwrap();
        assert_eq!(owner.restore(epoch), Err(RegistrationError::Publication));
        let mut stopped = era.stop().unwrap();
        trace_owners(&mut stopped, &[key]);
        complete(stopped);
        // Even after collector completion, only the one-shot rooted resume
        // carries the current generation and discharges restoration debt.
        assert_eq!(owner.restore(epoch), Err(RegistrationError::Publication));
        owner.begin_restore(false).unwrap().apply().unwrap();
        assert_eq!(
            owner.begin_publication(epoch).unwrap().publish(),
            Err(RegistrationError::Busy)
        );
        owner.retire_rooted(&roots[..1]).unwrap();
        finish_era(era);
    });
}

pub(crate) fn callback_panic_outside_trace_immediately_poisons_root_and_image_readers_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    for image in [false, true] {
        rooted_era(&mut |era, roots| {
            let mut owner = era
                .register(712, 1)
                .unwrap()
                .activate(era.heap_identity(), 712)
                .unwrap();
            let key = owner.key();
            owner.enter_native(&roots[..1]).unwrap();
            let stopped = era.stop().unwrap();
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if image {
                    let _ =
                        stopped.with_owner_image(key, |_| panic!("image callback outside trace"));
                } else {
                    let _ = stopped
                        .with_root_reader(key, |_reader| panic!("root callback outside trace"));
                }
            }));
            assert!(panic.is_err());
            assert_eq!(era.rendezvous().request(), Err(RendezvousError::Poisoned));
            drop(stopped);
            drop(owner);
            assert_eq!(
                era.finish().unwrap_err().reason,
                RegistrationError::Poisoned
            );
        });
    }
}

/// F5(a) RED-first regression: concurrent contention on a peer entry mutex
/// during `rendezvous::request()` must NEVER partially activate a stop epoch.
/// Before pre-acquisition, `request()` acquired and released each entry mutex
/// in `membership(&gate)` and validation, then mutated `gate.rendezvous` and
/// re-acquired every entry mutex in a second pass; a thread taking an entry
/// mutex between those two passes caused `request()` to return `Err(Busy)`
/// AFTER `gate.rendezvous.phase` had already advanced to `Phase::Stopping(ep)`.
pub(crate) fn request_concurrent_entry_contention_never_partially_activates_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    use std::sync::atomic::AtomicBool;
    rooted_era(&mut |era, roots| {
        let mut owner = era
            .register(731, 1)
            .unwrap()
            .activate(era.heap_identity(), 731)
            .unwrap();
        let key = owner.key();
        owner.enter_native(&roots[..1]).unwrap();

        let entry = era.registry().gate.state.lock().unwrap().entries[1].clone();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let contend = std::sync::Arc::new(AtomicBool::new(false));
        let contender_busy = std::sync::Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let contend_bg = contend.clone();
        let contender_busy_bg = contender_busy.clone();
        let contender = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                if contend_bg.load(Ordering::Acquire) {
                    contender_busy_bg.store(true, Ordering::SeqCst);
                    if contend_bg.load(Ordering::SeqCst) {
                        let _guard = entry.state.lock().unwrap();
                        std::hint::spin_loop();
                    }
                    contender_busy_bg.store(false, Ordering::Release);
                } else {
                    std::thread::yield_now();
                }
            }
        });

        let mut observed_busy = 0usize;
        let mut completed_epochs = 0usize;
        for _ in 0..4000 {
            let prev_epoch = {
                let gate = era.registry().gate.state.lock().unwrap();
                assert_eq!(gate.rendezvous.phase, Phase::Idle);
                gate.rendezvous.epoch
            };
            contend.store(true, Ordering::SeqCst);
            if observed_busy == 0 {
                // Guarantee the contender thread is scheduled and actively
                // contending on `entry.state` at least once even under heavy
                // parallel test load.
                while !contender_busy.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
            let res = era.rendezvous().request();
            contend.store(false, Ordering::SeqCst);
            // Dekker pair with the contender's `contender_busy_bg.store(true, SeqCst)` +
            // `contend_bg.load(SeqCst)`: this load MUST be `SeqCst` (not `Acquire`),
            // because on ARMv8.3-RCPC (Apple Silicon) `Acquire` (`LDAPR`) may reorder
            // before the preceding `SeqCst` store (`STLR`) and miss an active contender
            // locking `entry.state` without `gate`, causing `AllStopped::validate` to
            // map `entry_state` `Busy` into `RendezvousError::Publication`.
            while contender_busy.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            match res {
                Err(RendezvousError::Busy) => {
                    observed_busy += 1;
                    let gate = era.registry().gate.state.lock().unwrap();
                    assert_eq!(
                        gate.rendezvous.phase,
                        Phase::Idle,
                        "Busy refusal from request() must never leave phase at {:?} (epoch {} -> {})",
                        gate.rendezvous.phase,
                        prev_epoch,
                        gate.rendezvous.epoch
                    );
                    assert_eq!(
                        gate.rendezvous.epoch, prev_epoch,
                        "Busy refusal from request() must not advance epoch"
                    );
                }
                Ok(Request::Active(_)) => {
                    let mut stopped = loop {
                        match era.stop() {
                            Ok(s) => break s,
                            Err(RendezvousError::Busy) => std::thread::yield_now(),
                            Err(other) => panic!("unexpected stop error: {other:?}"),
                        }
                    };
                    trace_owners(&mut stopped, &[key]);
                    loop {
                        match stopped.complete() {
                            Ok(()) => break,
                            Err(f) if f.reason == RendezvousError::Busy => {
                                stopped = f.into_stopped();
                                std::thread::yield_now();
                            }
                            Err(f) => panic!("unexpected complete error: {:?}", f.reason),
                        }
                    }
                    completed_epochs += 1;
                    if observed_busy >= 16 && completed_epochs >= 16 {
                        break;
                    }
                }
                other => panic!("unexpected request outcome: {other:?}"),
            }
        }
        stop.store(true, Ordering::Relaxed);
        contender.join().unwrap();
        assert!(
            observed_busy > 0,
            "contender must actually cause Busy refusals during request()"
        );

        let _ = owner.leave_native().unwrap();
        owner.retire_rooted(&roots[..1]).unwrap();
        finish_era(era);
    });
}

/// F5(b)/(c)/(d) & F6: live `MutatorEntry::poll_word` contract via
/// `poll_word_load()` and `AtomicU64::from_ptr(poll_word_ptr().cast_mut())`,
/// proving clear-on-resume (`resume.rs:294`) and immediate `poison_with_gate`
/// marking BEFORE `RegistryGuard::drop`.
pub(crate) fn poll_word_stop_resume_poison_and_raw_ptr_contract_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    // Part 1: live `poll_word_ptr` + stop raises bit + clear-on-resume lowers it (F5(c), F5(d), F6).
    rooted_era(&mut |era, roots| {
        let heap = era.heap_identity();
        let permit = era.register(732, 1).unwrap();
        let key = permit.key();
        let rv = era.rendezvous();
        let (stopped_tx, stopped_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();

        std::thread::scope(|scope| {
            let _poison = PoisonOnUnwind(era.registry());
            let root = roots[0].clone();
            let handle = scope.spawn(move || {
                let mut owner = permit.activate(heap, 732).unwrap();
                let entry = owner.entry();
                assert_eq!(owner.poll_word_ptr(), entry.poll_word_ptr());
                assert_eq!(owner.poll_word_load(), 0);
                assert_eq!(entry.atomic_load_poll_word_ptr_for_test(), 0);
                assert_eq!(
                    owner.poll(|| Ok(vec![root.clone()])),
                    Ok(PollOutcome::Continue)
                );
                stopped_tx.send(()).unwrap();

                // Wait until keeper has requested the stop and raised STOP bit.
                resume_rx.recv().unwrap();
                assert_ne!(
                    owner.poll_word_load() & MutatorEntry::POLL_STOP_REQUESTED,
                    0,
                    "request() must raise POLL_STOP_REQUESTED on frozen entry"
                );
                assert_eq!(
                    entry.atomic_load_poll_word_ptr_for_test(),
                    owner.poll_word_load()
                );

                // Poll stops, acknowledges, restores, and clears POLL_STOP_REQUESTED (F5(c)).
                let outcome = owner.poll(|| Ok(vec![root.clone()])).unwrap();
                assert!(matches!(outcome, PollOutcome::Resumed { .. }));
                assert_eq!(
                    owner.poll_word_load() & MutatorEntry::POLL_STOP_REQUESTED,
                    0,
                    "clear-on-resume (resume.rs) must lower POLL_STOP_REQUESTED"
                );
                assert_eq!(entry.atomic_load_poll_word_ptr_for_test(), 0);
                assert_eq!(
                    owner.poll(|| panic!("clear poll_word must not invoke roots closure")),
                    Ok(PollOutcome::Continue)
                );
                owner.retire_rooted(&[root]).unwrap();
            });

            stopped_rx.recv().unwrap();
            let _ = active(rv.request().unwrap());
            resume_tx.send(()).unwrap();
            let mut stopped = loop {
                match era.stop() {
                    Ok(s) => break s,
                    Err(RendezvousError::Busy) => std::thread::yield_now(),
                    Err(other) => panic!("unexpected stop error: {other:?}"),
                }
            };
            trace_owners(&mut stopped, &[key]);
            complete(stopped);
            handle.join().unwrap();
        });
        finish_era(era);
    });

    // Part 2: `poison_with_gate` marks every peer entry's `poll_word` WHILE the
    // gate is still held (BEFORE `RegistryGuard::drop`), so removing the mark
    // from `poison_with_gate` immediately fails this assertion (F5(b)).
    rooted_era(&mut |era, _roots| {
        let heap = era.heap_identity();
        let permit = era.register(733, 1).unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (poisoned_tx, poisoned_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let _poison = PoisonOnUnwind(era.registry());
            let handle = scope.spawn(move || {
                let mut owner = permit.activate(heap, 733).unwrap();
                let entry = owner.entry();
                assert_eq!(entry.atomic_load_poll_word_ptr_for_test(), 0);
                ready_tx.send(entry).unwrap();
                poisoned_rx.recv().unwrap();
                assert_ne!(
                    owner.poll_word_load() & MutatorEntry::POLL_STOP_REQUESTED,
                    0
                );
                assert_eq!(
                    owner.poll(|| panic!("poisoned poll must not invoke roots closure")),
                    Err(RendezvousError::Poisoned)
                );
                drop(owner);
            });
            let entry = ready_rx.recv().unwrap();
            {
                let gate = retry(|| era.registry().lock().map_err(RendezvousError::from));
                era.registry().poison_with_gate(&gate);
                // Assert BEFORE `drop(gate)` so `RegistryGuard::drop` cannot mask a
                // missing mark inside `poison_with_gate`.
                assert_ne!(
                    entry.atomic_load_poll_word_ptr_for_test() & MutatorEntry::POLL_STOP_REQUESTED,
                    0,
                    "poison_with_gate must raise POLL_STOP_REQUESTED before gate release"
                );
            }
            poisoned_tx.send(()).unwrap();
            handle.join().unwrap();
        });
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}

/// F4: verify the fail-closed `verify_stopped` census check and the documented
/// `Mutator::poll` behavior deltas (Delta 1..4).
pub(crate) fn poll_word_behavior_deltas_and_verify_stopped_fail_closed_body<
    K: EraKeeper + std::fmt::Debug + 'static,
>(
    rooted_era: RootedEraFn<K>,
) {
    // Delta 1: `verify_stopped` fails closed with `Identity` when a `Running`
    // owner is missing from `frozen` during `Stopping`.
    rooted_era(&mut |era, _roots| {
        let owner = era
            .register(734, 1)
            .unwrap()
            .activate(era.heap_identity(), 734)
            .unwrap();
        let _ = active(era.rendezvous().request().unwrap());
        {
            let mut gate = era.registry().lock().unwrap();
            // Simulate a broken census by removing the Running owner from frozen.
            gate.rendezvous.frozen.clear();
            assert_eq!(
                verify_stopped(era.registry(), &gate),
                Err(RendezvousError::Identity),
                "verify_stopped must fail closed with Identity on a Running owner outside frozen"
            );
        }
        // Tear down via poison since we deliberately broke the census in this sub-era.
        era.registry().poison();
        drop(owner);
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });

    // Delta 2: `NativeStopped` frozen by a completed stop retains
    // `POLL_STOP_REQUESTED` in `Phase::Idle`, so a non-keeper owner's `poll()`
    // returns `Err(Busy)` until `leave_native()` clears it.
    rooted_era(&mut |era, roots| {
        let heap = era.heap_identity();
        let permit = era.register(735, 1).unwrap();
        let key = permit.key();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (stopped_done_tx, stopped_done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let _poison = PoisonOnUnwind(era.registry());
            let root = roots[0].clone();
            let handle = scope.spawn(move || {
                let mut owner = permit.activate(heap, 735).unwrap();
                owner.enter_native(&[root.clone()]).unwrap();
                entered_tx.send(()).unwrap();
                stopped_done_rx.recv().unwrap();
                assert_ne!(
                    owner.poll_word_load() & MutatorEntry::POLL_STOP_REQUESTED,
                    0
                );
                assert_eq!(
                    owner.poll(|| Ok(vec![root.clone()])),
                    Err(RendezvousError::Busy),
                    "NativeStopped frozen by a completed stop must fail closed with Busy on poll()"
                );
                let _ = owner.leave_native().unwrap();
                assert_eq!(
                    owner.poll_word_load() & MutatorEntry::POLL_STOP_REQUESTED,
                    0,
                    "leave_native must clear POLL_STOP_REQUESTED"
                );
                assert_eq!(
                    owner.poll(|| Ok(vec![root.clone()])),
                    Ok(PollOutcome::Continue)
                );
                owner.retire_rooted(&[root]).unwrap();
            });
            entered_rx.recv().unwrap();
            let mut stopped = retry(|| era.stop());
            trace_owners(&mut stopped, &[key]);
            complete(stopped);
            stopped_done_tx.send(()).unwrap();
            handle.join().unwrap();
        });
        finish_era(era);
    });

    // Delta 3: a non-Running (`StartingStopped`) owner with a clear `poll_word`
    // polling during `DrainingResumes` returns `Continue` without touching the gate.
    rooted_era(&mut |era, roots| {
        let mut owner0 = era
            .register(736, 1)
            .unwrap()
            .activate(era.heap_identity(), 736)
            .unwrap();
        let key0 = owner0.key();
        let epoch = active(era.rendezvous().request().unwrap());
        owner0.acknowledge(epoch, &roots[..1]).unwrap();
        let mut owner1 = era
            .register(737, 1)
            .unwrap()
            .activate(era.heap_identity(), 737)
            .unwrap();
        let mut stopped = era.stop().unwrap();
        trace_owners(&mut stopped, &[key0]);
        complete(stopped);
        // Era is now in `DrainingResumes` waiting on owner0; owner1 is still
        // `StartingStopped` with clear poll_word -> poll returns Continue.
        assert_eq!(
            era.registry().gate.state.lock().unwrap().rendezvous.phase,
            Phase::DrainingResumes
        );
        assert_eq!(owner1.poll_word_load(), 0);
        assert_eq!(
            owner1.poll(|| panic!("clear StartingStopped poll must not build roots")),
            Ok(PollOutcome::Continue)
        );
        owner0.begin_restore(false).unwrap().apply().unwrap();
        owner0.retire_rooted(&roots[..1]).unwrap();
        owner1.retire_rooted(&roots[..1]).unwrap();
        finish_era(era);
    });

    // Delta 4: `park.poisoned` without `Phase::Poisoned` immediately returns
    // `Err(Poisoned)` from a non-keeper owner's `poll()` because poison raises
    // `POLL_STOP_REQUESTED`.
    rooted_era(&mut |era, _roots| {
        let heap = era.heap_identity();
        let permit = era.register(738, 1).unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let _poison = PoisonOnUnwind(era.registry());
            let (poisoned_tx, poisoned_rx) = std::sync::mpsc::channel();
            let handle = scope.spawn(move || {
                let mut owner = permit.activate(heap, 738).unwrap();
                ready_tx.send(()).unwrap();
                poisoned_rx.recv().unwrap();
                assert_ne!(
                    owner.poll_word_load() & MutatorEntry::POLL_STOP_REQUESTED,
                    0
                );
                assert_eq!(
                    owner.poll(|| panic!("poisoned poll must not invoke roots closure")),
                    Err(RendezvousError::Poisoned)
                );
                drop(owner);
            });
            ready_rx.recv().unwrap();
            era.registry().poison();
            assert_eq!(
                era.registry().gate.state.lock().unwrap().rendezvous.phase,
                Phase::Idle,
                "external registry.poison() sets park.poisoned without changing Phase::Idle"
            );
            poisoned_tx.send(()).unwrap();
            handle.join().unwrap();
        });
        assert_eq!(
            era.finish().unwrap_err().reason,
            RegistrationError::Poisoned
        );
    });
}
