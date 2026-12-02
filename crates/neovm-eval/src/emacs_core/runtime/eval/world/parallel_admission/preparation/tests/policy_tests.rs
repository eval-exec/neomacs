use super::super::super::super::Baton;
use super::super::super::OwnedParallelError;
use super::super::super::factory::{AdmissionFailure, AdmissionPlan, ProductionPlan};
use super::super::PreparedAdmission;
use super::super::SerialRecovery;
use super::{
    ClosedPreparationFailure, ClosedSource, PreparationPolicy, PreparationResources, RecoverSerial,
};
use crate::emacs_core::eval::Context;
use neovm_value::tagged::value::TaggedValue;
use std::mem::ManuallyDrop;
use std::sync::Arc;

fn source() -> Context {
    let mut source = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    source.setup_thread_locals();
    source.set_variable("window-dead-windows-table", TaggedValue::NIL);
    source.gc_collect_exact();
    source
}

fn install_weak_dead_windows_table(source: &mut Context) -> TaggedValue {
    let table =
        source
            .tagged_heap
            .alloc_hash_table(neovm_value::value::LispHashTable::new_with_options(
                neovm_value::value::HashTableTest::Eql,
                0,
                Some(neovm_value::value::HashTableWeakness::Value),
                1.5,
                0.8125,
            ));
    source.set_variable("window-dead-windows-table", table);
    table
}

#[test]
fn pentry_e2b_closed_preparation_admits_the_preserved_weak_table_without_reclamation_gc() {
    let mut source = source();
    install_weak_dead_windows_table(&mut source);
    source.gc_collect_exact();
    let table = source
        .builtin_var_value_by_name("window-dead-windows-table")
        .unwrap();
    let collections = source.tagged_heap.gc_collections();
    let recovery = {
        // SAFETY: `source` is not re-entered until `recover_serial_context` below.
        let PreparedAdmission {
            collector,
            keeper,
            frozen,
            recovery,
        } = unsafe { source.prepare_closed_source() }
            .unwrap_or_else(|_| panic!("closed preparation"));
        // Closed preparation preserves the table (no retirement); since E3
        // slice 1 the preserved eligible table no longer refuses production
        // admission.
        assert!(matches!(recovery, SerialRecovery::Unchanged));
        let projection = match ProductionPlan.admit(collector, keeper, frozen) {
            Ok(projection) => projection,
            Err(failure) => {
                let AdmissionFailure {
                    reason,
                    collector,
                    keeper,
                } = failure;
                drop(collector);
                drop(keeper);
                panic!("preserved eligible weak table admits production plan: {reason:?}");
            }
        };
        let (collector, keeper) = projection
            .finish()
            .expect("admitted production era finishes");
        drop(collector);
        drop(keeper);
        recovery
    };
    source.recover_serial_context(recovery);
    assert_eq!(
        source.builtin_var_value_by_name("window-dead-windows-table"),
        Some(table),
        "unchanged recovery preserves the original table object"
    );
    assert_eq!(
        source.tagged_heap.gc_collections(),
        collections,
        "admitting the table runs no reclamation collection"
    );
}

#[test]
fn pentry_e2b_closed_preparation_empty_context_success_ends_before_recovery() {
    let mut source = source();
    let identity = source.tagged_heap.heap_identity();
    // SAFETY: `source` is not re-entered until `recover_serial_context` below.
    let PreparedAdmission {
        collector,
        keeper,
        frozen,
        recovery,
    } = unsafe { source.prepare_closed_source() }.unwrap_or_else(|_| panic!("closed preparation"));
    assert_eq!(collector.heap_identity(), identity);
    assert_eq!(frozen.heap_identity(), identity);
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    drop(frozen);
    drop(collector);
    drop(keeper);
    source.recover_serial_context(recovery);
    assert!(neovm_value::tagged::gc::tagged_heap_is_current(
        &source.tagged_heap
    ));
}

#[test]
fn pentry_e2b_closed_preparation_actual_census_failure_retains_keeper() {
    let mut source = source();
    let world = Arc::clone(&source.obarray.lease.0);
    let before = Arc::strong_count(&world);
    let loan = world.green.borrow_mut();
    // SAFETY: test checks failure path before drain; `source` is never
    // re-entered after `prepare_closed_source`.
    let mut failure = match unsafe { source.prepare_closed_source() } {
        Ok(_) => panic!("actual Green slot loan must refuse census"),
        Err(failure) => failure,
    };
    assert_eq!(failure.reason, OwnedParallelError::Busy);
    assert!(
        matches!(&*failure._resources, PreparationResources::Keeper(keeper) if keeper.held_here())
    );
    assert_eq!(Arc::strong_count(&world), before + 1);
    // SAFETY: test-only cleanup. This fixture has never parked, exported,
    // detached, or transferred anything. Production has no extraction method.
    let resources = unsafe { ManuallyDrop::take(&mut failure._resources) };
    drop(failure);
    drop(resources);
    drop(loan);
    assert_eq!(Arc::strong_count(&world), before);
}

#[test]
fn pentry_e2b_closed_preparation_failure_before_keeper_never_installs_tls() {
    let mut source = source();
    // SAFETY: unit test simulating detached preparation failure; `source` is
    // not evaluated while cleared.
    unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&source.tagged_heap) };
    let failure = ClosedSource::fail(
        &mut source,
        SerialRecovery::Unchanged,
        PreparationResources::<Baton>::BeforeKeeper,
        OwnedParallelError::Poisoned,
    );
    assert_eq!(failure.reason, OwnedParallelError::Poisoned);
    drop(failure);
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    source.setup_thread_locals();
}

#[test]
fn pentry_e2b_recovering_preparation_failure_still_installs_tls() {
    let mut source = source();
    // SAFETY: unit test simulating detached preparation failure; `source` is
    // not evaluated while cleared.
    unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&source.tagged_heap) };
    let reason = RecoverSerial::fail(
        &mut source,
        SerialRecovery::Unchanged,
        PreparationResources::<Baton>::BeforeKeeper,
        OwnedParallelError::Poisoned,
    );
    assert_eq!(reason, OwnedParallelError::Poisoned);
    assert!(neovm_value::tagged::gc::tagged_heap_is_current(
        &source.tagged_heap
    ));
}

#[test]
fn pentry_e2b_recovering_preparation_preserves_weak_table_without_gc() {
    let mut source = source();
    let saved = install_weak_dead_windows_table(&mut source);
    assert!(saved.is_hash_table());
    let before = source.tagged_heap.gc_collections();
    // SAFETY: `source` is not re-entered until `recover_serial_context` below.
    let PreparedAdmission {
        collector,
        keeper,
        frozen,
        recovery,
    } = unsafe { source.prepare_owned_admission() }.expect("ordinary serial preparation");
    assert!(matches!(recovery, SerialRecovery::Unchanged));
    drop(frozen);
    drop(collector);
    drop(keeper);
    source.recover_serial_context(recovery);
    assert_eq!(
        source.tagged_heap.gc_collections(),
        before,
        "preparation must not run a spurious serial GC to retire window-dead-windows-table"
    );
    assert_eq!(
        source.builtin_var_value_by_name("window-dead-windows-table"),
        Some(saved),
        "window-dead-windows-table eq identity must survive preparation and recovery"
    );
}

fn abandoned_failure(action: impl FnOnce(ClosedPreparationFailure<'_>)) {
    let mut source = source();
    let world = Arc::clone(&source.obarray.lease.0);
    let keeper = source.issue_green_baton().expect("actual keeper");
    let frozen = source
        .capture_parallel_legacy_roots(&keeper)
        .expect("actual census");
    let count = Arc::strong_count(&world);
    // SAFETY: unit test simulating detached preparation failure; `source` is
    // not evaluated while cleared.
    unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&source.tagged_heap) };
    let failure = ClosedSource::fail(
        &mut source,
        SerialRecovery::Unchanged,
        PreparationResources::Census { frozen, keeper },
        OwnedParallelError::Start,
    );
    assert!(matches!(
        &*failure._resources,
        PreparationResources::Census { .. }
    ));
    action(failure);
    assert_eq!(
        Arc::strong_count(&world),
        count,
        "failed resources must remain retained"
    );
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
}

#[test]
fn pentry_e2b_closed_preparation_drop_retains_resources_without_recovery() {
    abandoned_failure(|failure| drop(failure));
}

#[test]
fn pentry_e2b_closed_preparation_forget_retains_resources_without_recovery() {
    abandoned_failure(|failure| std::mem::forget(failure));
}

#[test]
fn pentry_e2b_closed_preparation_unwind_retains_resources_without_recovery() {
    abandoned_failure(|failure| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _failure = failure;
            panic!("CLOSED_PREPARATION_FAILURE_UNWIND");
        }));
        assert!(result.is_err());
    });
}
