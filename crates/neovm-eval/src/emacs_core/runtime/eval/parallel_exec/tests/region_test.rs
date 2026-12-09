//! Owner cons allocation cursors (`OwnerAllocRegion`). The bump writes the
//! owner's region, not `heap.jit`.
//!
//! Parallel owner regions are cons-only; parallel float/bignum allocation uses
//! N2 (`NumericStorage`). The serial/JIT float bump window on `TaggedHeap`
//! stays intact and untouched by parallel owner bumps. These rows drove the
//! region through the deleted VmExec frame arena; they now drive it
//! directly, as the serial owner's book (`owner_book.rs`) does.

use crate::emacs_core::eval::Context;
use crate::test_utils::unit_runtime;
use neovm_value::tagged::gc::{ConsTailRefund, OwnerAllocRegion};
use std::mem::size_of;

#[test]
fn two_owners_bump_disjoint_cons_runs_and_leave_the_heap_windows_closed() {
    let mut context = Context::new(unit_runtime());
    // SAFETY: this test thread owns the context. Closing the serial regions
    // is an in-place heap operation; the view is not moved.
    unsafe { context.tagged_heap_mut().close_alloc_regions() };
    let heap = context.tagged_heap();
    assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
    assert_eq!(heap.jit_float_window_for_test(), (0, 0));

    let mut owner_a = OwnerAllocRegion::new();
    let mut owner_b = OwnerAllocRegion::new();
    let base_a = 0x1_0000;
    let base_b = 0x2_0000;
    owner_a.install_cons_free_list(base_a, 4);
    owner_b.install_cons_block_tail(base_b, 4, 7);

    let cons_a = owner_a.take_cons_cell().expect("owner A cons");
    let cons_b = owner_b.take_cons_cell().expect("owner B cons");
    let cons_a_next = owner_a.take_cons_cell().expect("owner A second cons");

    assert_eq!(cons_a, base_a);
    assert_eq!(cons_b, base_b);
    assert_ne!(cons_a, cons_b);
    assert_eq!(cons_a_next, base_a + size_of::<usize>() * 2);
    // A bump that wrote `heap.jit` would move these windows or return the
    // heap cursor instead of the installed bases.
    assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
    assert_eq!(heap.jit_float_window_for_test(), (0, 0));
    assert!(owner_b.take_cons_cell().expect("owner B still has its run") != cons_a_next);
}

fn cons_stride() -> usize {
    size_of::<usize>() * 2
}

/// Taking cells leaves the run open (an owner's poll that does not block
/// does not close it). Only the close that precedes a stop publication
/// closes it, and the closed region is what a publication may follow.
#[test]
fn the_run_stays_open_until_the_stop_close() {
    let mut context = Context::new(unit_runtime());
    // SAFETY: this test thread owns the context. Closing the serial regions
    // is an in-place heap operation; the view is not moved.
    unsafe { context.tagged_heap_mut().close_alloc_regions() };
    let mut owner = OwnerAllocRegion::new();
    let base = 0x5_0000;
    owner.install_cons_free_list(base, 4);

    let first = owner.take_cons_cell().expect("first cons");
    let second = owner.take_cons_cell().expect("the run is still open");
    assert_eq!(first, base);
    assert_eq!(second, base + cons_stride());
    assert!(!owner.is_closed(), "an open book does not publish");
    assert_eq!(
        owner.take_cons_cell().expect("the run is still open"),
        base + 2 * cons_stride()
    );

    let refund = owner.close_for_stop();
    assert_eq!(
        refund.cons,
        ConsTailRefund::FreeList {
            first: base + 3 * cons_stride(),
            cells: 1,
        }
    );
    assert!(owner.take_cons_cell().is_none());
    assert!(
        owner.is_closed(),
        "the stop close leaves a publishable book"
    );
    let heap = context.tagged_heap();
    assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
    assert_eq!(heap.jit_float_window_for_test(), (0, 0));
}

#[test]
fn stop_close_rewinds_a_block_tail_and_is_idempotent() {
    let mut owner = OwnerAllocRegion::new();
    let base = 0x7_0000;
    owner.install_cons_block_tail(base, 3, 11);
    assert_eq!(owner.take_cons_cell().expect("one cell"), base);
    let refund = owner.close_for_stop();
    assert_eq!(
        refund.cons,
        ConsTailRefund::Rewind {
            block: 11,
            first: base + cons_stride(),
            cells: 2,
        }
    );
    assert!(owner.take_cons_cell().is_none());
    let again = owner.close_for_stop();
    assert_eq!(again.cons, ConsTailRefund::None);
}

#[test]
fn serial_jit_float_window_stays_intact_across_owner_cons_bumps() {
    let mut context = Context::new(unit_runtime());
    // SAFETY: this test thread owns the context.
    unsafe { context.tagged_heap_mut().close_alloc_regions() };
    assert_eq!(context.tagged_heap().jit_float_window_for_test(), (0, 0));

    // SAFETY: this test thread owns the context and allocates one serial float.
    let f = unsafe { context.tagged_heap_mut().alloc_float_inline(3.25) };
    assert_eq!(f.as_float(), Some(3.25));
    let opened = context.tagged_heap().jit_float_window_for_test();
    assert_ne!(
        opened,
        (0, 0),
        "serial float bump window must remain active"
    );
    assert!(opened.0 <= opened.1);

    let mut owner = OwnerAllocRegion::new();
    owner.install_cons_free_list(0x9_0000, 2);
    assert_eq!(owner.take_cons_cell(), Some(0x9_0000));
    assert_eq!(
        context.tagged_heap().jit_float_window_for_test(),
        opened,
        "owner cons bump must not disturb serial/JIT float window"
    );
    let _ = owner.close_for_stop();
    assert_eq!(context.tagged_heap().jit_float_window_for_test(), opened);

    // SAFETY: this test thread owns the context.
    unsafe { context.tagged_heap_mut().close_alloc_regions() };
    assert_eq!(context.tagged_heap().jit_float_window_for_test(), (0, 0));
}
