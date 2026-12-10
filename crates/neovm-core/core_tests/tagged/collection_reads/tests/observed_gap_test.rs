//! Native false-positive hits refine protocol bounds without losing live reads.
//!
//! Each nextest isolation owns its process environment. The heap constructors
//! select GEN0 temporarily; all owners kept across GC are explicit Context
//! roots. Shared observation marks never substitute for this mutator's ledger.

use super::*;
use crate::emacs_core::eval::Context;
use crate::emacs_core::jit::compile::{
    neovm_jit_setcar_collection as neovm_jit_setcar,
    neovm_jit_setcdr_collection as neovm_jit_setcdr,
};
use crate::heap_types::LispString;
use crate::tagged::gc::{BarrierWindow, neovm_jit_unobserved_collection_owner};
use crate::tagged::header::{ConsCell, ConsWord};
use crate::tagged::value::TAG_MASK;
use neovm_value::test_support::authority::{
    set_concurrent_active_for_test, take_satb_shared_for_test,
};

struct ObservedMode;

impl ObservedMode {
    fn begin() -> Self {
        force_compiled_journal_for_test(Some(CompiledJournalMode::Observed));
        Self
    }
}

impl Drop for ObservedMode {
    fn drop(&mut self) {
        force_compiled_journal_for_test(None);
    }
}

fn context() -> Context {
    let mut context = crate::test_utils::new_context();
    neovm_eval::test_support::authority::set_gc_stress_for_test(&mut context, false);
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    unsafe { context.tagged_heap_mut() }.set_gc_threshold(usize::MAX);
    context
}

fn address(owner: TaggedValue) -> usize {
    owner.bits() & !TAG_MASK
}

fn rooted_cons_triplet(context: &mut Context) -> [TaggedValue; 3] {
    let mut owners = std::array::from_fn(|_| {
        // SAFETY: serial test setup; the WorldView is used in place and never swapped.
        unsafe { context.tagged_heap_mut() }.alloc_cons(TaggedValue::make_int(97), TaggedValue::NIL)
    });
    owners.sort_unstable_by_key(|owner| address(*owner));
    assert!(address(owners[0]) < address(owners[1]));
    assert!(address(owners[1]) < address(owners[2]));
    for owner in owners {
        context.push_specpdl_root(owner);
    }
    owners
}

fn native_setcar(context: &mut Context, owner: TaggedValue, value: TaggedValue) {
    let vmctx = (context as *mut Context).cast::<u8>();
    assert_eq!(
        // SAFETY: the test frame supplies the live `ctx` and argument words; the shim contract holds.
        unsafe { neovm_jit_setcar(vmctx, owner.bits() as i64, value.bits() as i64) },
        value.bits() as i64,
    );
}

fn exclude_middle(context: &Context, owners: [TaggedValue; 3]) -> BarrierWindow {
    let [left, target, right] = owners;
    let (_, certificate) = capture(|| (left.cons_car(), right.cons_car()));
    let certificate = certificate.expect("the observed endpoints are coherent");
    assert!(certificate.unchanged());
    assert!(!unsafe { is_observed(target.bits()) });
    let hull = context.tagged_heap().jit_barrier_window_for_test();
    assert!(hull.covers(address(target)));
    assert_eq!(
        // SAFETY: `target` is a live cons word this test mutator owns.
        unsafe { neovm_jit_unobserved_collection_owner(target.bits() as i64) },
        1
    );
    let gap = compiled_observation_gate(BarrierWindow::NONE)
        .excluded_for_test()
        .expect("the target lies in a locally empty interval");
    assert!(gap.covers(address(target)));
    assert!(!gap.covers(address(left)));
    assert!(!gap.covers(address(right)));
    let published = context.tagged_heap().jit_barrier_window_for_test();
    // One native arc cannot exclude an interior hole and the hull exterior
    // together. Retain the proved hole without admitting any exterior owner.
    assert!(hull.contains_window(published));
    assert!(published.covers(address(left)) && published.covers(address(right)));
    gap
}

#[test]
fn observed_exterior_refusal_does_not_block_later_interior_cons_gap() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    let mut owners: [TaggedValue; 4] = std::array::from_fn(|_| {
        // SAFETY: serial test setup; the WorldView is used in place and never swapped.
        unsafe { context.tagged_heap_mut() }.alloc_cons(TaggedValue::make_int(97), TaggedValue::NIL)
    });
    owners.sort_unstable_by_key(|owner| address(*owner));
    for pair in owners.windows(2) {
        assert!(address(pair[0]) < address(pair[1]));
    }
    for owner in owners {
        context.push_specpdl_root(owner);
    }
    let [exterior, left, interior, right] = owners;
    assert_eq!(
        context.tagged_heap().collection_dump_window(),
        BarrierWindow::NONE
    );
    let (_, endpoints) = capture(|| (left.cons_car(), right.cons_car()));
    let endpoints = endpoints.expect("the retained live endpoints surround only the interior cell");
    let hull = context.tagged_heap().jit_barrier_window_for_test();
    assert!(hull.covers(address(left)) && hull.covers(address(right)));
    assert!(hull.covers(address(interior)));
    assert!(!hull.covers(address(exterior)));
    assert!(!unsafe { is_observed(exterior.bits()) } && !unsafe { is_observed(interior.bits()) });
    assert!(
        compiled_observation_gate(BarrierWindow::NONE)
            .excluded_for_test()
            .is_none()
    );

    // A completed setter can reach this cold helper after an obsolete native
    // refusal. An owner already outside the original hull needs no exemption
    // and must not occupy the one retained interval before an interior miss.
    assert_eq!(
        // SAFETY: `exterior` is a live cons word this test mutator owns.
        unsafe { neovm_jit_unobserved_collection_owner(exterior.bits() as i64) },
        0,
        "an exterior refusal cannot reserve an irrelevant gap",
    );
    assert!(
        compiled_observation_gate(BarrierWindow::NONE)
            .excluded_for_test()
            .is_none()
    );
    assert_eq!(context.tagged_heap().jit_barrier_window_for_test(), hull);

    assert_eq!(
        // SAFETY: `interior` is a live cons word this test mutator owns.
        unsafe { neovm_jit_unobserved_collection_owner(interior.bits() as i64) },
        1,
        "the first useful interior refusal must still learn its interval",
    );
    let gap = compiled_observation_gate(BarrierWindow::NONE)
        .excluded_for_test()
        .expect("the interior cell lies in a locally empty interval");
    assert!(gap.covers(address(interior)));
    for owner in [exterior, left, right] {
        assert!(!gap.covers(address(owner)));
    }
    let published = context.tagged_heap().jit_barrier_window_for_test();
    assert!(hull.contains_window(published));
    assert!(!published.covers(address(exterior)));
    assert!(published.covers(address(left)) && published.covers(address(right)));
    assert!(endpoints.unchanged());
}

#[test]
fn observed_unobserved_cons_gap_closes_before_a_new_certificate() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    let owners = rooted_cons_triplet(&mut context);
    let [left, target, right] = owners;
    let (_, endpoints) = capture(|| (left.cons_car(), right.cons_car()));
    let endpoints = endpoints.expect("retained endpoint reads");
    exclude_middle(&context, owners);
    let revision = LispCollectionRevision::current();
    native_setcar(&mut context, target, TaggedValue::make_int(12));
    assert_eq!(LispCollectionRevision::current(), revision);
    assert!(endpoints.unchanged());

    let (result, reads) = capture(|| target.cons_car());
    assert_eq!(result, TaggedValue::make_int(12));
    let reads = reads.expect("a first read after the unobserved store");
    assert!(reads.unchanged());
    assert!(
        compiled_observation_gate(BarrierWindow::NONE)
            .excluded_for_test()
            .is_none()
    );
    assert!(
        context
            .tagged_heap()
            .jit_barrier_window_for_test()
            .covers(address(target))
    );
    assert_eq!(
        // SAFETY: `target` is a live cons word this test mutator owns.
        unsafe { neovm_jit_unobserved_collection_owner(target.bits() as i64) },
        0
    );
    native_setcar(&mut context, target, TaggedValue::make_int(23));
    assert_eq!(
        LispCollectionRevision::current().steps_since_for_test(revision),
        1
    );
    assert!(
        !reads.unchanged(),
        "the newly observed dependency is journaled"
    );
    assert!(endpoints.unchanged(), "only the target changed");
}

#[test]
fn observed_gc_pruning_preserves_empty_gap_and_live_certificate() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    let roots = context.save_specpdl_roots();
    let owners = rooted_cons_triplet(&mut context);
    let [left, target, right] = owners;
    let gap = exclude_middle(&context, owners);
    let (_, reads) = capture(|| left.cons_car());
    let reads = reads.expect("only the left observed owner stays live");
    context.restore_specpdl_roots(roots);
    context.push_specpdl_root(left);
    context.push_specpdl_root(target);
    context.gc_collect_exact();
    assert!(context.tagged_heap().owns_heap_value_for_test(left));
    assert!(context.tagged_heap().owns_heap_value_for_test(target));
    assert!(!context.tagged_heap().owns_heap_value_for_test(right));
    assert_eq!(
        compiled_observation_gate(BarrierWindow::NONE).excluded_for_test(),
        Some(gap)
    );
    let published = context.tagged_heap().jit_barrier_window_for_test();
    assert!(published.covers(address(left)));
    assert!(!published.covers(address(target)));
    assert!(reads.unchanged());
    native_setcar(&mut context, left, TaggedValue::make_int(23));
    assert!(
        !reads.unchanged(),
        "GC retained the live observed dependency"
    );
}

#[test]
fn observed_heap_switch_dump_change_discards_empty_gap() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut first = context();
    let owners = rooted_cons_triplet(&mut first);
    exclude_middle(&first, owners);
    let (_, reads) = capture(|| owners[0].cons_car());
    let reads = reads.expect("the first heap's owner remains retained");

    let parked_first = first.park_for_test();
    let mut second = context();
    // This valid writable image allocation outlives both heaps, as an actual
    // pdump mapping does. No fabricated header or non-object address is used.
    let image = Box::leak(Box::new(ConsCell::new_unattached_for_test(
        TaggedValue::make_int(7),
        TaggedValue::NIL,
    )));
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    unsafe {
        second
            .tagged_heap_mut()
            .register_mapped_cons_range(image, 1)
    };
    let dump = second.tagged_heap().collection_dump_window();
    assert_ne!(dump, BarrierWindow::NONE);
    assert!(
        compiled_observation_gate(dump)
            .excluded_for_test()
            .is_none()
    );
    assert!(
        second
            .tagged_heap()
            .jit_barrier_window_for_test()
            .covers(image as *mut ConsCell as usize)
    );
    let _parked_second = second.park_for_test();
    let mut first = parked_first.resume_for_test().expect("resume first");
    assert!(
        compiled_observation_gate(BarrierWindow::NONE)
            .excluded_for_test()
            .is_none()
    );
    assert!(reads.unchanged());
    native_setcar(&mut first, owners[0], TaggedValue::make_int(23));
    assert!(!reads.unchanged());
}

#[test]
fn observed_concurrent_barrier_overrides_empty_gap() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    let owners = rooted_cons_triplet(&mut context);
    let target = owners[1];
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    let old_child =
        unsafe { context.tagged_heap_mut() }.alloc_cons(TaggedValue::make_int(7), TaggedValue::NIL);
    context.push_specpdl_root(old_child);
    target.set_car(old_child);
    let gap = exclude_middle(&context, owners);
    let hull = context.tagged_heap().jit_barrier_window_for_test();
    // SAFETY: serial test setup (same view contract); no concurrent marker has
    // been launched on this heap and none can run during the call.
    unsafe { set_concurrent_active_for_test(context.tagged_heap_mut(), true) };
    assert_eq!(
        context.tagged_heap().jit_barrier_window_for_test(),
        BarrierWindow::ALL
    );
    assert_eq!(
        // SAFETY: `target` is a live cons word this test mutator owns.
        unsafe { neovm_jit_unobserved_collection_owner(target.bits() as i64) },
        0
    );
    native_setcar(&mut context, target, TaggedValue::NIL);
    assert!(
        // SAFETY: serial test setup (same view contract); the SATB handoff
        // belongs to this serial fixture and no marker can drain it.
        unsafe { take_satb_shared_for_test(context.tagged_heap_mut()) }.contains(&old_child)
    );
    // SAFETY: serial test setup (same view contract); no concurrent marker has
    // been launched on this heap and none can run during the call.
    unsafe { set_concurrent_active_for_test(context.tagged_heap_mut(), false) };
    assert_eq!(
        compiled_observation_gate(BarrierWindow::NONE).excluded_for_test(),
        Some(gap)
    );
    assert!(hull.contains_window(context.tagged_heap().jit_barrier_window_for_test()));
}

#[test]
fn observed_tracking_refusal_keeps_full_setter_and_reopens_gap_after_disarm() {
    use crate::tagged::gc::WriteTrackingMode;

    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    let [left, target, right] = rooted_cons_triplet(&mut context);
    let (_, endpoints) = capture(|| (left.cons_car(), right.cons_car()));
    let endpoints = endpoints.expect("retained endpoint observations");
    assert!(!unsafe { is_observed(target.bits()) });

    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    unsafe { context.tagged_heap_mut() }
        .set_write_tracking_mode(WriteTrackingMode::OwnersAndRecords);
    assert_eq!(
        context.tagged_heap().jit_barrier_window_for_test(),
        BarrierWindow::ALL
    );
    assert_eq!(
        // SAFETY: `target` is a live cons word this test mutator owns.
        unsafe { neovm_jit_unobserved_collection_owner(target.bits() as i64) },
        0
    );
    native_setcar(&mut context, target, TaggedValue::make_int(12));
    assert!(context.tagged_heap().is_dirty_owner(target));
    assert!(
        compiled_observation_gate(BarrierWindow::NONE)
            .excluded_for_test()
            .is_none()
    );
    assert!(endpoints.unchanged());

    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    unsafe { context.tagged_heap_mut() }.set_write_tracking_mode(WriteTrackingMode::Disabled);
    assert_eq!(
        // SAFETY: `target` is a live cons word this test mutator owns.
        unsafe { neovm_jit_unobserved_collection_owner(target.bits() as i64) },
        1
    );
    assert!(
        compiled_observation_gate(BarrierWindow::NONE)
            .excluded_for_test()
            .is_some_and(|gap| gap.covers(address(target)))
    );
    let (value, current) = capture(|| target.cons_car());
    assert_eq!(value, TaggedValue::make_int(12));
    let current = current.expect("a new read closes the unobserved gap");
    native_setcar(&mut context, target, TaggedValue::make_int(23));
    assert!(!current.unchanged());
    assert!(endpoints.unchanged());
}

#[test]
fn observed_cons_gap_retains_vector_and_string_dependencies() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    let [cons, target, right] = rooted_cons_triplet(&mut context);
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    let vector = unsafe { context.tagged_heap_mut() }.alloc_vector(vec![TaggedValue::make_int(8)]);
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    let string = unsafe { context.tagged_heap_mut() }.alloc_string(LispString::from_utf8("abc"));
    for owner in [vector, string] {
        context.push_specpdl_root(owner);
    }
    let (_, reads) = capture(|| {
        cons.cons_car();
        right.cons_car();
        vector.as_vector_data().expect("vector").at(0);
        string.as_str_owned().expect("string");
    });
    let reads = reads.expect("all three real collection dependencies");
    assert_eq!(
        // SAFETY: `target` is a live cons word this test mutator owns.
        unsafe { neovm_jit_unobserved_collection_owner(target.bits() as i64) },
        1
    );
    let gap = compiled_observation_gate(BarrierWindow::NONE)
        .excluded_for_test()
        .expect("empty target interval");
    assert!(gap.covers(address(target)));
    let published = context.tagged_heap().jit_barrier_window_for_test();
    for owner in [cons, right, vector] {
        assert!(!gap.covers(address(owner)));
        assert!(published.covers(address(owner)));
    }
    assert!(
        unsafe { is_observed(string.bits()) },
        "the independent string guard remains armed"
    );
    native_setcar(&mut context, target, TaggedValue::make_int(12));
    assert!(reads.unchanged());
    assert!(crate::tagged::mutate::set_vector_slot(
        vector,
        0,
        TaggedValue::make_int(23)
    ));
    assert!(
        !reads.unchanged(),
        "a different tag still bounds the Cons exclusion"
    );
}

#[test]
fn observed_mode_transition_republishes_an_off_capture_dependency() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    let owner =
        unsafe { context.tagged_heap_mut() }.alloc_cons(TaggedValue::make_int(7), TaggedValue::NIL);
    context.push_specpdl_root(owner);
    force_compiled_journal_for_test(Some(CompiledJournalMode::Off));
    let (_, reads) = capture(|| {
        assert_eq!(owner.cons_car(), TaggedValue::make_int(7));
        assert!(!unsafe { is_observed(owner.bits()) });
        force_compiled_journal_for_test(Some(CompiledJournalMode::Observed));
        assert_eq!(owner.cons_car(), TaggedValue::make_int(7));
        assert!(
            unsafe { is_observed(owner.bits()) },
            "an Off-mode recent hit cannot skip publication"
        );
        native_setcar(&mut context, owner, TaggedValue::make_int(23));
    });
    assert!(
        reads.is_none(),
        "the dependency's read still precedes its native mutation"
    );
}

#[test]
fn observed_interior_cons_refinement_preserves_growth_vector_and_record_gate() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    let [left, target, right] = rooted_cons_triplet(&mut context);
    let (_, endpoints) = capture(|| (left.cons_car(), right.cons_car()));
    let endpoints = endpoints.expect("the retained endpoint values are coherent");

    // The three cells share one allocation block. New array owners cannot
    // occupy either empty cell interval, and the initial hull rejects them.
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    let vector = unsafe { context.tagged_heap_mut() }.alloc_vector(vec![TaggedValue::make_int(31)]);
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    let record = unsafe { context.tagged_heap_mut() }.alloc_record(vec![TaggedValue::make_int(41)]);
    for owner in [vector, record] {
        context.push_specpdl_root(owner);
        assert!(!unsafe { is_observed(owner.bits()) });
    }
    let hull = context.tagged_heap().jit_barrier_window_for_test();
    assert!(hull.covers(address(target)));
    for owner in [vector, record] {
        assert!(
            !hull.covers(address(owner)),
            "the new array starts on the native outside-hull path"
        );
    }

    let revision = LispCollectionRevision::current();
    native_setcar(&mut context, target, TaggedValue::make_int(12));
    let published = context.tagged_heap().jit_barrier_window_for_test();
    for owner in [vector, record] {
        assert!(
            !published.covers(address(owner)),
            "an interior Cons miss must not move a growth array into the native shim gate"
        );
    }
    assert_eq!(LispCollectionRevision::current(), revision);
    assert!(endpoints.unchanged(), "only the unobserved cell changed");
    assert_eq!(target.cons_car(), TaggedValue::make_int(12));
    assert!(published.covers(address(left)) && published.covers(address(right)));
    native_setcar(&mut context, left, TaggedValue::make_int(23));
    assert!(!endpoints.unchanged(), "observed stores still invalidate");
}

#[test]
fn observed_alternating_interior_and_growth_cons_stores_do_not_expand_hull_gate() {
    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();
    let [left, target, right] = rooted_cons_triplet(&mut context);
    let (_, endpoints) = capture(|| (left.cons_car(), right.cons_car()));
    let endpoints = endpoints.expect("retained endpoints surround the old cell");
    // SAFETY: serial test setup; the WorldView is used in place and never swapped.
    let growth = unsafe { context.tagged_heap_mut() }
        .alloc_cons(TaggedValue::make_int(31), TaggedValue::NIL);
    context.push_specpdl_root(growth);
    let hull = context.tagged_heap().jit_barrier_window_for_test();
    assert!(hull.covers(address(target)));
    assert!(
        !hull.covers(address(growth)),
        "the fresh tconc cell begins outside the observed hull"
    );
    let revision = LispCollectionRevision::current();
    let vmctx = (&mut context as *mut Context).cast::<u8>();
    for value in 1..=16 {
        let value = TaggedValue::make_int(value);
        native_setcar(&mut context, target, value);
        let exclusion = compiled_observation_gate(BarrierWindow::NONE)
            .excluded_for_test()
            .expect("the first old-cell refusal retains its empty interval");
        assert!(exclusion.covers(address(target)));
        assert!(
            !context
                .tagged_heap()
                .jit_barrier_window_for_test()
                .covers(address(growth)),
            "an old-cell store must not send the next fresh-cell store into the shim"
        );
        // Calling the completed-store shim also exercises a stale refusal
        // already in flight; such a refusal cannot expand the native hull.
        assert_eq!(
            // SAFETY: the test frame supplies the live `ctx` and argument words; the shim contract holds.
            unsafe { neovm_jit_setcdr(vmctx, growth.bits() as i64, value.bits() as i64) },
            value.bits() as i64
        );
        assert_eq!(
            compiled_observation_gate(BarrierWindow::NONE).excluded_for_test(),
            Some(exclusion),
            "a disjoint stale refusal cannot replace the retained interval"
        );
        assert!(
            !context
                .tagged_heap()
                .jit_barrier_window_for_test()
                .covers(address(growth)),
            "alternating empty regions must not republish a larger native gate"
        );
    }
    assert_eq!(LispCollectionRevision::current(), revision);
    assert!(endpoints.unchanged());
    assert!(!unsafe { is_observed(target.bits()) } && !unsafe { is_observed(growth.bits()) });
    assert_eq!(target.cons_car(), TaggedValue::make_int(16));
    assert_eq!(growth.cons_cdr(), TaggedValue::make_int(16));
    native_setcar(&mut context, left, TaggedValue::make_int(23));
    assert!(
        !endpoints.unchanged(),
        "the hull still covers live observed cells"
    );
}

#[test]
fn observed_itu_engaged_blocks_unobserved_gap_refinement_and_keeps_all_window() {
    use neovm_value::tagged::mutate::{
        ConsPrepareDecision, ConsSlot, ConsWriteSink, ConsWriteSinkVtable, ConsWriteTicket,
    };
    use std::ptr::NonNull;

    unsafe extern "C" fn nop_prepare(_: NonNull<()>, _: usize, _: ConsSlot) -> ConsPrepareDecision {
        ConsPrepareDecision::Unwatched
    }
    unsafe extern "C" fn nop_premark(_: NonNull<()>, _: usize, _: ConsSlot, _: ConsWriteTicket) {}
    unsafe extern "C" fn nop_publish(_: NonNull<()>, _: usize, _: ConsSlot, _: ConsWriteTicket) {}
    unsafe extern "C" fn nop_cancel(_: NonNull<()>, _: ConsWriteTicket) {}
    unsafe extern "C" fn nop_bump(_: NonNull<()>, _: usize, _: ConsSlot) {}
    unsafe extern "C" fn nop_complete(_: NonNull<()>, _: usize, _: ConsSlot) {}

    static NOP_VTABLE: ConsWriteSinkVtable = ConsWriteSinkVtable {
        prepare: nop_prepare,
        premark: nop_premark,
        publish: nop_publish,
        cancel: nop_cancel,
        bump_overflow: nop_bump,
        complete_overflow: nop_complete,
    };

    crate::test_utils::init_test_tracing();
    let _mode = ObservedMode::begin();
    let mut context = context();

    // 1. Discriminating baseline BEFORE ITU engages: with an active Observed
    //    collection envelope whose hull covers `target1`, `neovm_jit_unobserved_collection_owner`
    //    MUST return 1 (admitting gap refinement).
    let [left1, target1, right1] = rooted_cons_triplet(&mut context);
    let (_, cert1) = capture(|| (left1.cons_car(), right1.cons_car()));
    assert!(cert1.expect("coherent baseline capture").unchanged());
    assert!(!unsafe { is_observed(target1.bits()) });
    assert!(
        context
            .tagged_heap()
            .jit_barrier_window_for_test()
            .covers(address(target1)),
        "active observed hull must cover baseline target1"
    );
    assert_eq!(
        unsafe { neovm_jit_unobserved_collection_owner(target1.bits() as i64) },
        1,
        "without ITU engaged, an unobserved interior cons must admit gap refinement"
    );

    // 2. Engage ITU on this heap (install sink if not already bound, then engage).
    {
        let heap = unsafe { context.tagged_heap_mut() };
        let sink = ConsWriteSink::new(heap.heap_identity(), 1, &NOP_VTABLE, NonNull::dangling());
        let _ = unsafe { heap.install_cons_write_sink(sink) };
        unsafe { heap.set_itu_cons_engaged(true) }.expect("engage ITU");
    }
    assert_eq!(
        context.tagged_heap().jit_barrier_window_for_test(),
        BarrierWindow::ALL
    );

    // 3. Allocate a second triplet inside a live Observed envelope covering
    //    `target2`. Deleting the `itu_cons_engaged_from_raw` guard at
    //    `barrier_window.rs:745` causes this call to return 1 instead of 0.
    let [left2, target2, right2] = rooted_cons_triplet(&mut context);
    let (_, cert2) = capture(|| (left2.cons_car(), right2.cons_car()));
    assert!(cert2.expect("coherent engaged capture").unchanged());
    assert!(!unsafe { is_observed(target2.bits()) });
    assert_eq!(
        unsafe { neovm_jit_unobserved_collection_owner(target2.bits() as i64) },
        0,
        "L-b: engaged ITU MUST refuse unobserved gap refinement even under an active Observed hull"
    );
    assert_eq!(
        context.tagged_heap().jit_barrier_window_for_test(),
        BarrierWindow::ALL,
        "L-b: engaged ITU MUST keep HEAP_JIT_BARRIER pinned to BarrierWindow::ALL"
    );

    // Cleanly disengage before Context drop.
    unsafe { context.tagged_heap_mut().set_itu_cons_engaged(false) }.expect("disengage ITU");
}
