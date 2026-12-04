use super::image::PublishedGcWork;
use super::*;
use crate::symbol::parallel::SymbolBacking;
use crate::tagged::gc::FacadeEpochRetention;
use crate::tagged::gc::ProofEra as ParallelHeapEra;
use crate::tagged::gc::ProofEraFinishFailure as EraFinishFailure;

type MutatorEra<'a, K> = dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>)) + 'a;
type Prepare<'a, K> =
    dyn FnMut(&K) -> Result<(FacadeEpochRetention, SymbolBacking), RegistrationError> + 'a;
use crate::tagged::gc::mark_word::MarkWord;
use crate::tagged::value::TaggedValue;

fn epoch(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}
fn finish<K: EraKeeper>(era: ParallelHeapEra<'_, K>) {
    let (collector, keeper) = era.finish().unwrap();
    drop(collector);
    drop(keeper);
}

pub(super) fn activate_retry<'era>(
    mut permit: MutatorPermit<'era>,
    heap: HeapIdentity,
    owner: u64,
) -> Mutator<'era> {
    loop {
        match permit.activate(heap, owner) {
            Ok(token) => return token,
            Err(failed) if failed.reason == RegistrationError::Busy => {
                permit = failed.into_permit();
                std::thread::yield_now();
            }
            Err(failed) => panic!("activation failed: {failed:?}"),
        }
    }
}
pub(super) fn finish_retry(mut token: Mutator<'_>, epoch: NonZeroU64) {
    loop {
        match token.finish(epoch) {
            Ok(()) => return,
            Err(failed) if failed.reason == RegistrationError::Busy => {
                token = failed.into_owner();
                std::thread::yield_now();
            }
            Err(failed) => panic!("retirement failed: {failed:?}"),
        }
    }
}

fn two_destination_threads_publish_one_canonical_census<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let initial = era.stopped_summaries().unwrap().census().unwrap();
        let heap = era.heap_identity();
        let permits = [era.register(1, 8).unwrap(), era.register(2, 8).unwrap()];
        std::thread::scope(|scope| {
            for (index, permit) in permits.into_iter().enumerate() {
                scope.spawn(move || {
                    let owner = index as u64 + 1;
                    let mut token = activate_retry(permit, heap, owner);
                    assert_eq!(token.thread, std::thread::current().id());
                    {
                        let mut run = token.run_access().expect("Idle census run admission");
                        let state = run.state();
                        state.hot.allocated_count = owner as usize;
                        state.hot.bytes_since_gc = owner as usize * 16;
                        state.hot.pacing.promoted_since_major = owner as usize * 10;
                        state.hot.pacing.minors_since_major = owner as usize;
                        state.hot.remset.push(TaggedValue::NIL);
                        state.hot.major_cons_writes.push(TaggedValue::NIL);
                    }
                    finish_retry(token, epoch(1));
                });
            }
        });
        let view = era.stopped_summaries().unwrap();
        let total = view.census().unwrap();
        assert_eq!(total.entries, 3); // frozen serial owner plus BOTH real tokens
        assert_eq!(total.retiring, 2);
        assert_eq!(total.allocated_count, initial.allocated_count + 3);
        assert_eq!(total.bytes_since_gc, initial.bytes_since_gc + 48);
        assert_eq!(
            total.promoted_since_major,
            initial.promoted_since_major + 30
        );
        assert_eq!(total.minors_since_major, initial.minors_since_major + 3);
        assert_eq!(total.remembered_words, initial.remembered_words + 2);
        assert_eq!(total.cons_writes, initial.cons_writes + 2);
        let mut visited = Vec::new();
        view.visit_work(|key, work| {
            if matches!(
                work,
                PublishedGcWork::Remembered(_) | PublishedGcWork::ConsWrite(_)
            ) && key.owner != 0
            {
                visited.push(key.owner);
            }
        })
        .unwrap();
        visited.sort_unstable();
        assert_eq!(visited, [1, 1, 2, 2]);
        drop(view);
        finish(era);
    });
}

fn cancelled_starts_are_never_runnable_and_owner_can_retry<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let first = era.register(17, 2).unwrap();
        let old = first.key();
        drop(first);
        let permit = era.register(17, 2).unwrap();
        assert_ne!(permit.key(), old);
        let heap = era.heap_identity();
        permit.activate(heap, 17).unwrap().finish(epoch(1)).unwrap();
        let census = era.stopped_summaries().unwrap().census().unwrap();
        assert_eq!(census.entries, 2);
        assert_eq!(census.cancelled_starts, 1);
        finish(era);
    });
}

fn wrong_start_heap_or_owner_returns_the_live_permit<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let other = super::super::TaggedHeap::new();
        let permit = era.register(1, 2).unwrap();
        let failure = permit.activate(other.heap_identity(), 1).unwrap_err();
        assert_eq!(failure.reason, RegistrationError::WrongHeap);
        let failure = failure
            .into_permit()
            .activate(era.heap_identity(), 99)
            .unwrap_err();
        assert_eq!(failure.reason, RegistrationError::WrongOwner);
        failure
            .into_permit()
            .activate(era.heap_identity(), 1)
            .unwrap()
            .finish(epoch(1))
            .unwrap();
        finish(era);
    });
}

fn wrong_key_heap_owner_and_generation_refuse_without_changes<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let permit = era.register(1, 0).unwrap();
        let key = permit.key();
        let foreign = super::super::TaggedHeap::new();
        let gate = era.registry().lock().unwrap();
        for (mut bad, expected) in [
            (key, RegistrationError::WrongHeap),
            (key, RegistrationError::WrongOwner),
            (key, RegistrationError::StaleRegistration),
        ] {
            match expected {
                RegistrationError::WrongHeap => bad.heap = foreign.heap_identity(),
                RegistrationError::WrongOwner => bad.owner += 1,
                _ => bad.generation = epoch(key.generation.get() + 1),
            }
            assert_eq!(era.registry().validate(&gate, bad).unwrap_err(), expected);
        }
        assert_eq!(gate.entries.len(), 2);
        drop(gate);
        drop(permit);
        finish(era);
    });
}

/// `wait_request_for` documents "Expiry is `Busy`", but the gate and the
/// owner's entry are taken with `try_lock`, and a contended lock returned
/// `Busy` at once, before the deadline (the 77el `pentry_l62` TSan red: the
/// keeper held the gate or entry while it requested the stop). Contention
/// now waits, as `poll_target_epoch` retries it: with the gate, then the
/// entry, held by someone else and no stop pending, the bounded wait runs
/// to its deadline and only then reports `Busy`. Held here on the waiting
/// thread itself, where `try_lock` reports the same `WouldBlock`.
fn wait_request_for_waits_out_gate_and_entry_contention<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let budget = std::time::Duration::from_millis(200);
        let owner = era
            .register(1, 0)
            .unwrap()
            .activate(era.heap_identity(), 1)
            .unwrap();
        let gate = era.registry().lock().unwrap();
        let started = std::time::Instant::now();
        let waited = owner.wait_request_for(budget);
        let gate_elapsed = started.elapsed();
        drop(gate);
        assert_eq!(waited, Err(RendezvousError::Busy));
        assert!(
            gate_elapsed >= budget,
            "a contended gate ended the wait after {gate_elapsed:?}, before its {budget:?} budget"
        );
        let entry = owner.entry();
        let held = entry.state.lock().unwrap();
        let started = std::time::Instant::now();
        let waited = owner.wait_request_for(budget);
        let entry_elapsed = started.elapsed();
        drop(held);
        assert_eq!(waited, Err(RendezvousError::Busy));
        assert!(
            entry_elapsed >= budget,
            "a contended entry ended the wait after {entry_elapsed:?}, before its {budget:?} budget"
        );
        owner.finish(epoch(1)).unwrap();
        finish(era);
    });
}

fn generation_exhaustion_and_duplicate_owner_leave_membership_unchanged<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let permit = era.register(1, 0).unwrap();
        assert_eq!(
            era.register(1, 0).unwrap_err(),
            RegistrationError::DuplicateOwner
        );
        let mut gate = era.registry().lock().unwrap();
        let before = gate.entries.len();
        let next = gate.next_registration;
        gate.generation_limit = next;
        drop(gate);
        assert_eq!(
            era.register(2, 0).unwrap_err(),
            RegistrationError::Exhausted
        );
        let gate = era.registry().lock().unwrap();
        assert_eq!(gate.entries.len(), before);
        assert_eq!(gate.next_registration, next);
        drop(gate);
        drop(permit);
        finish(era);
    });
}

fn running_or_starting_owner_cannot_be_omitted_from_summary<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let permit = era.register(1, 0).unwrap();
        assert!(matches!(
            era.stopped_summaries(),
            Err(RegistrationError::Busy)
        ));
        let mut token = permit.activate(era.heap_identity(), 1).unwrap();
        assert!(matches!(
            era.stopped_summaries(),
            Err(RegistrationError::Busy)
        ));
        token
            .begin_publication(epoch(1))
            .unwrap()
            .publish()
            .unwrap();
        assert_eq!(
            era.stopped_summaries().unwrap().census().unwrap().entries,
            2
        );
        token.finish(epoch(1)).unwrap();
        finish(era);
    });
}

fn owner_publication_restores_exact_image_and_refuses_old_epoch<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let mut token = era
            .register(1, 3)
            .unwrap()
            .activate(era.heap_identity(), 1)
            .unwrap();
        {
            let mut run = token.run_access().unwrap();
            run.state().hot.pacing.promoted_since_major = 47;
        }
        token
            .begin_publication(epoch(1))
            .unwrap()
            .publish()
            .unwrap();
        assert_eq!(token.restore(epoch(2)), Err(RegistrationError::Publication));
        token.restore(epoch(1)).unwrap();
        assert_eq!(
            token
                .local
                .as_ref()
                .unwrap()
                .hot
                .pacing
                .promoted_since_major,
            47
        );
        assert_eq!(
            token.begin_publication(epoch(1)).unwrap().publish(),
            Err(RegistrationError::Publication)
        );
        token.finish(epoch(2)).unwrap();
        finish(era);
    });
}

fn outstanding_worker_loan_refuses_publication_and_retirement_then_recovers<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let mut token = era
            .register(1, 0)
            .unwrap()
            .activate(era.heap_identity(), 1)
            .unwrap();
        let loan = token.take_young_loan().unwrap();
        assert_eq!(
            token.begin_publication(epoch(1)).unwrap().publish(),
            Err(RegistrationError::OutstandingLoan)
        );
        let failed = token.finish(epoch(1)).unwrap_err();
        assert_eq!(failed.reason, RegistrationError::OutstandingLoan);
        let mut token = failed.into_owner();
        token.return_young_loan(loan).unwrap();
        token.finish(epoch(1)).unwrap();
        finish(era);
    });
}

fn wrong_owner_worker_return_keeps_the_only_payload_for_retry<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let heap = era.heap_identity();
        let mut first = era.register(1, 0).unwrap().activate(heap, 1).unwrap();
        let mut second = era.register(2, 0).unwrap().activate(heap, 2).unwrap();
        let loan = first.take_young_loan().unwrap();
        let failed = second.return_young_loan(loan).unwrap_err();
        assert_eq!(failed.reason, RegistrationError::WrongOwner);
        first.return_young_loan(failed.into_loan()).unwrap();
        first.finish(epoch(1)).unwrap();
        second.finish(epoch(1)).unwrap();
        finish(era);
    });
}

fn young_resolver_checks_one_canonical_entry_and_retiring_generation<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let token = era
            .register(1, 0)
            .unwrap()
            .activate(era.heap_identity(), 1)
            .unwrap();
        let key = token.key();
        let young = token.entry.young;
        token.finish(epoch(1)).unwrap();
        let mut view = era.stopped_summaries().unwrap();
        assert_eq!(view.with_young(key, young, |log| log.id()).unwrap(), young);
        let mut bad = key;
        bad.generation = epoch(key.generation.get() + 1);
        assert_eq!(
            view.with_young(bad, young, |_| ()),
            Err(RegistrationError::StaleRegistration)
        );
        assert_eq!(view.census().unwrap().retiring, 1);
        drop(view);
        finish(era);
    });
}

fn panic_abandonment_poison_retains_owner_state_and_world_authority<
    K: EraKeeper + std::fmt::Debug,
>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let initial = era.registry().gate.state.lock().unwrap().entries.len();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut token = era
                .register(1, 3)
                .unwrap()
                .activate(era.heap_identity(), 1)
                .unwrap();
            token.local.as_mut().unwrap().push_nil_root_slot();
            panic!("owner failed before publication");
        }));
        assert!(result.is_err());
        assert!(matches!(
            era.stopped_summaries(),
            Err(RegistrationError::Poisoned)
        ));
        assert_eq!(
            era.registry().gate.state.lock().unwrap().entries.len(),
            initial + 1
        );
        let failed = era.finish().unwrap_err();
        assert_eq!(failed.reason, RegistrationError::Poisoned);
        assert!(failed.era.core.keeper.is_some());
        drop(failed); // Conservative fallback retains the World and entry set.
    });
}

fn unfinished_token_drop_and_lost_loan_fail_closed<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let mut token = era
            .register(1, 0)
            .unwrap()
            .activate(era.heap_identity(), 1)
            .unwrap();
        let loan = token.take_young_loan().unwrap();
        drop(loan);
        assert_eq!(
            token.begin_publication(epoch(1)).err(),
            Some(RegistrationError::Poisoned)
        );
        drop(token);
        assert!(matches!(
            era.finish(),
            Err(EraFinishFailure {
                reason: RegistrationError::Poisoned,
                ..
            })
        ));
    });
}

fn summary_reentry_refuses_busy_instead_of_blocking_keeper<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let view = era.stopped_summaries().unwrap();
        assert_eq!(era.register(1, 0).unwrap_err(), RegistrationError::Busy);
        assert!(matches!(
            era.stopped_summaries(),
            Err(RegistrationError::Busy)
        ));
        assert_eq!(view.census().unwrap().entries, 1);
        drop(view);
        drop(era.register(1, 0).unwrap());
        finish(era);
    });
}

fn root_capacity_failure_returns_unclaimed_permit_for_safe_cancellation<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let permit = era.register(1, usize::MAX).unwrap();
        let failed = permit.activate(era.heap_identity(), 1).unwrap_err();
        assert_eq!(failed.reason, RegistrationError::Capacity);
        drop(failed.into_permit());
        assert_eq!(
            era.stopped_summaries()
                .unwrap()
                .census()
                .unwrap()
                .cancelled_starts,
            1
        );
        finish(era);
    });
}

fn pending_root_retirement_failure_preserves_entry_and_allows_explicit_transfer<
    K: EraKeeper + std::fmt::Debug,
>(
    with_mutator_era: &mut MutatorEra<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let mut token = era
            .register(1, 1)
            .unwrap()
            .activate(era.heap_identity(), 1)
            .unwrap();
        token.local.as_mut().unwrap().push_nil_root_slot();
        token.finish(epoch(1)).unwrap();
        let failed = era.finish().unwrap_err();
        assert_eq!(failed.reason, RegistrationError::PendingRoots);
        let gate = failed.era.registry().lock().unwrap();
        let entry = &gate.entries[1];
        let mut state = entry.state.lock().unwrap();
        let mut image = state
            .image
            .take_for(entry.key.heap, entry.young)
            .unwrap()
            .unwrap();
        let retained = image.take_root_scratch_bits_for_test();
        // SAFETY: reinstalling the exact verified image just taken from `entry`.
        unsafe { state.image.install(entry.key.heap, entry.young, image) }.unwrap();
        assert_eq!(retained.len(), 1);
        // NIL is immediate; no heap referent is released by this transfer.
        drop(retained);
        drop(state);
        drop(gate);
        finish(failed.era);
    });
}

fn old_registration_key_is_rejected_after_reentering_the_same_world<K: EraKeeper>(
    with_mutator_era: &mut MutatorEra<'_, K>,
    prepare: &mut Prepare<'_, K>,
) {
    with_mutator_era(&mut |era| {
        let token = era
            .register(1, 0)
            .unwrap()
            .activate(era.heap_identity(), 1)
            .unwrap();
        let old = token.key();
        token.finish(epoch(1)).unwrap();
        let (collector, keeper) = era.finish().unwrap();
        let again = unsafe {
            // SAFETY: the core shell passes the World retained-keeper adapter.
            ParallelHeapEra::admit_with(collector, keeper, |keeper| prepare(keeper))
        }
        .unwrap();
        let permit = again.register(1, 0).unwrap();
        let new = permit.key();
        assert_eq!(old.heap, new.heap);
        assert_eq!(old.owner, new.owner);
        assert_eq!(old.registration, new.registration);
        assert_ne!(old.generation, new.generation);
        let gate = again.registry().lock().unwrap();
        assert_eq!(
            again.registry().validate(&gate, old).unwrap_err(),
            RegistrationError::StaleRegistration
        );
        drop(gate);
        drop(permit);
        finish(again);
    });
}

#[test]
fn checked_generation_issuer_refuses_wrap_without_changing_the_counter() {
    let counter = AtomicU64::new(u64::MAX - 1);
    assert_eq!(issue_generation(&counter).unwrap().get(), u64::MAX - 1);
    assert_eq!(
        issue_generation(&counter),
        Err(RegistrationError::Exhausted)
    );
    assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
}

/// One moved mutator-era test. The core shell opens the mutator era and
/// passes the World keeper preparation. The generation-counter test stays
/// `#[test]` here.
pub(crate) fn run_mutator_registration_era_test<K: EraKeeper + std::fmt::Debug>(
    name: &str,
    with_mutator_era: &mut MutatorEra<'_, K>,
    prepare: &mut Prepare<'_, K>,
) {
    match name {
        "two_destination_threads_publish_one_canonical_census" => {
            two_destination_threads_publish_one_canonical_census(with_mutator_era)
        }
        "cancelled_starts_are_never_runnable_and_owner_can_retry" => {
            cancelled_starts_are_never_runnable_and_owner_can_retry(with_mutator_era)
        }
        "wrong_start_heap_or_owner_returns_the_live_permit" => {
            wrong_start_heap_or_owner_returns_the_live_permit(with_mutator_era)
        }
        "wrong_key_heap_owner_and_generation_refuse_without_changes" => {
            wrong_key_heap_owner_and_generation_refuse_without_changes(with_mutator_era)
        }
        "wait_request_for_waits_out_gate_and_entry_contention" => {
            wait_request_for_waits_out_gate_and_entry_contention(with_mutator_era)
        }
        "generation_exhaustion_and_duplicate_owner_leave_membership_unchanged" => {
            generation_exhaustion_and_duplicate_owner_leave_membership_unchanged(with_mutator_era)
        }
        "running_or_starting_owner_cannot_be_omitted_from_summary" => {
            running_or_starting_owner_cannot_be_omitted_from_summary(with_mutator_era)
        }
        "owner_publication_restores_exact_image_and_refuses_old_epoch" => {
            owner_publication_restores_exact_image_and_refuses_old_epoch(with_mutator_era)
        }
        "outstanding_worker_loan_refuses_publication_and_retirement_then_recovers" => {
            outstanding_worker_loan_refuses_publication_and_retirement_then_recovers(
                with_mutator_era,
            )
        }
        "wrong_owner_worker_return_keeps_the_only_payload_for_retry" => {
            wrong_owner_worker_return_keeps_the_only_payload_for_retry(with_mutator_era)
        }
        "young_resolver_checks_one_canonical_entry_and_retiring_generation" => {
            young_resolver_checks_one_canonical_entry_and_retiring_generation(with_mutator_era)
        }
        "panic_abandonment_poison_retains_owner_state_and_world_authority" => {
            panic_abandonment_poison_retains_owner_state_and_world_authority(with_mutator_era)
        }
        "unfinished_token_drop_and_lost_loan_fail_closed" => {
            unfinished_token_drop_and_lost_loan_fail_closed(with_mutator_era)
        }
        "summary_reentry_refuses_busy_instead_of_blocking_keeper" => {
            summary_reentry_refuses_busy_instead_of_blocking_keeper(with_mutator_era)
        }
        "root_capacity_failure_returns_unclaimed_permit_for_safe_cancellation" => {
            root_capacity_failure_returns_unclaimed_permit_for_safe_cancellation(with_mutator_era)
        }
        "pending_root_retirement_failure_preserves_entry_and_allows_explicit_transfer" => {
            pending_root_retirement_failure_preserves_entry_and_allows_explicit_transfer(
                with_mutator_era,
            )
        }
        "old_registration_key_is_rejected_after_reentering_the_same_world" => {
            old_registration_key_is_rejected_after_reentering_the_same_world(
                with_mutator_era,
                prepare,
            )
        }
        other => panic!("unknown mutator registration era test {other}"),
    }
}
