//! The write barrier's owner window (`barrier_window.rs`) invariants across
//! collector transitions and heap installations.

use super::fake_image::FakeImage;
use super::*;

fn test_heap() -> TaggedHeap {
    let mut heap = TaggedHeap::new();
    // SAFETY: serial fixture; the heap is exclusively borrowed by the test
    // thread and no other mutator or compiled leaf runs across the publication.
    unsafe { heap.publish_barrier_window() };
    heap
}

/// The window is republished at each writer of its inputs: the dump span,
/// a real concurrent mark's launch and join, the tracking mode, and every
/// heap (re)installation.
#[test]
fn the_window_is_republished_at_every_writer_of_its_inputs() {
    crate::test_utils::init_test_tracing();
    let mut heap = test_heap();
    set_tagged_heap(&mut heap);
    assert_eq!(published_barrier_window(), BarrierWindow::NONE);

    let fake = FakeImage::leak(false);
    let image = fake.register_cons(&mut heap);
    let span = BarrierWindow::span(heap.dump_addr_lo, heap.dump_addr_hi);
    assert!(span.covers(image.bits() & !7));
    assert_eq!(published_barrier_window(), span, "extend_dump_span");
    let second = fake.register_vector(&mut heap);
    let wider = BarrierWindow::span(heap.dump_addr_lo, heap.dump_addr_hi);
    assert!(wider.covers(image.bits() & !7) && wider.covers(second.bits() & !7));
    assert_eq!(published_barrier_window(), wider, "a second image object");

    heap.set_write_tracking_mode(WriteTrackingMode::OwnersAndRecords);
    assert_eq!(
        published_barrier_window(),
        BarrierWindow::ALL,
        "tracking on"
    );
    heap.set_write_tracking_mode(WriteTrackingMode::Disabled);
    assert_eq!(published_barrier_window(), wider, "tracking off");

    let root = heap.alloc_cons(TaggedValue::fixnum(1), TaggedValue::NIL);
    // The first partition cycle is stop-the-world; the second is concurrent.
    heap.collect_rooted(std::iter::once(root));
    heap.concurrent_begin();
    heap.seed_root(root);
    assert_eq!(published_barrier_window(), wider, "before the launch");
    heap.launch_concurrent_mark();
    assert_eq!(published_barrier_window(), BarrierWindow::ALL, "launch");
    while !heap.concurrent_mark_done() {
        std::thread::yield_now();
    }
    heap.join_concurrent_mark();
    assert_eq!(published_barrier_window(), wider, "join");
    heap.reseed_runtime_and_remembered_roots();
    heap.seed_root(root);
    let bytes_before = heap.live_bytes();
    heap.incremental_drain_all();
    heap.incremental_finish_for_test(bytes_before, std::time::Instant::now());
    heap.finish_incremental_sweep_now_for_test();
    assert_eq!(published_barrier_window(), wider, "after the sweep");

    // Installing another heap re-derives its window; reinstalling this one
    // re-derives this one's; uninstalling clears it.
    let mut other = test_heap();
    // SAFETY: bare `TaggedHeap` unit test switching to `other`; seed the prior
    // window so `set_tagged_heap(&mut other)` must still re-derive `NONE`.
    unsafe { clear_tagged_heap_if_installed(&heap) };
    TAGGED_HEAP_BARRIER_WINDOW.with(|w| w.set(wider));
    set_tagged_heap(&mut other);
    assert_eq!(
        published_barrier_window(),
        BarrierWindow::NONE,
        "other heap"
    );
    // SAFETY: bare `TaggedHeap` unit test switching back to `heap`.
    unsafe { clear_tagged_heap_if_installed(&other) };
    set_tagged_heap(&mut heap);
    assert_eq!(published_barrier_window(), wider, "reinstalled");
    // SAFETY: bare `TaggedHeap` unit test checking barrier-window reset on clear.
    unsafe { clear_tagged_heap_if_installed(&heap) };
    assert_eq!(
        published_barrier_window(),
        BarrierWindow::NONE,
        "uninstalled"
    );
    set_tagged_heap(&mut heap);
}

/// The window's own arithmetic: empty, all, and a span's two edges.
#[test]
fn the_window_covers_exactly_its_span() {
    assert!(!BarrierWindow::NONE.covers(0));
    assert!(!BarrierWindow::NONE.covers(0x1000));
    assert!(BarrierWindow::ALL.covers(0));
    assert!(BarrierWindow::ALL.covers(usize::MAX - 7));
    let w = BarrierWindow::span(0x1000, 0x2000);
    assert!(!w.covers(0x0ff8));
    assert!(w.covers(0x1000));
    assert!(w.covers(0x1ff8));
    assert!(!w.covers(0x2000));
    assert_eq!(BarrierWindow::span(0x2000, 0x1000), BarrierWindow::NONE);
}

/// The heap field compiled code reads always equals the thread-local mirror
/// the Rust stores read, across every transition.
#[test]
fn compiled_code_and_rust_stores_see_the_same_window() {
    crate::test_utils::init_test_tracing();
    let mut heap = test_heap();
    set_tagged_heap(&mut heap);
    let same = |heap: &TaggedHeap, what: &str| {
        assert_eq!(
            heap.jit_barrier_window_for_test(),
            published_barrier_window(),
            "{what}"
        );
    };
    same(&heap, "new heap");
    let _image = FakeImage::leak(false).register_cons(&mut heap);
    same(&heap, "dump span");
    heap.set_write_tracking_mode(WriteTrackingMode::OwnersAndRecords);
    same(&heap, "tracking on");
    heap.set_write_tracking_mode(WriteTrackingMode::Disabled);
    same(&heap, "tracking off");
    // SAFETY: serial test heap; no concurrent marker has been launched and none can run during the call.
    unsafe { heap.set_concurrent_active_for_test(true) };
    same(&heap, "marking");
    // SAFETY: serial test heap; no concurrent marker has been launched and none can run during the call.
    unsafe { heap.set_concurrent_active_for_test(false) };
    same(&heap, "not marking");
}

/// value-gc C4: TLS helpers `current_collection_dump_window` and
/// `publish_collection_observation_window` must use raw field projections
/// (`addr_of!`) instead of creating `&TaggedHeap` from `TAGGED_HEAP`, so they
/// do not invalidate a live mutable borrow to a disjoint heap field.
#[test]
fn c4_tls_barrier_window_queries_do_not_invalidate_disjoint_heap_field_mut_borrow() {
    use super::aliasable::AliasableBox;
    use crate::tagged::gc::CompiledObservationGate;

    let heap = AliasableBox::new(TaggedHeap::new());
    let root = heap.root();
    // SAFETY: `heap` lives until `clear_tagged_heap_root_if_installed` below.
    unsafe { set_tagged_heap_root(root) };

    // Borrow a disjoint non-barrier field (`cons_live_count`) mutably across
    // both TLS barrier-window helpers. Materializing `&*heap` over the whole
    // `TaggedHeap` retags `cons_live_count` as SharedReadOnly and triggers
    // Stacked Borrows / Tree Borrows UB when `live_count` is written below.
    let live_count: &mut usize = unsafe { &mut (*root.as_ptr()).cons_live_count };
    *live_count += 1;
    let dump = current_collection_dump_window();
    assert_eq!(dump, BarrierWindow::NONE);
    publish_collection_observation_window(CompiledObservationGate::NONE);
    *live_count += 1;
    assert_eq!(*live_count, 2);

    // SAFETY: `heap` is still live and no other TLS borrow remains.
    unsafe {
        (*root.as_ptr()).detach_store_protocol();
        clear_tagged_heap_root_if_installed(root);
    }
    drop(heap);
}

#[test]
fn barrier_window_union_with_linear_covers_both_wrapping_and_non_wrapping_windows() {
    // Empty and linear-linear cases.
    let a = BarrierWindow::span(0x1000, 0x2000);
    let b = BarrierWindow::span(0x4000, 0x5000);
    assert_eq!(BarrierWindow::NONE.union_with_linear(a), a);
    assert_eq!(a.union_with_linear(BarrierWindow::NONE), a);
    let u = a.union_with_linear(b);
    assert!(u.contains_window(a));
    assert!(u.contains_window(b));
    assert_eq!(u, BarrierWindow::span(0x1000, 0x5000));

    // Wrapping window: covers everything EXCEPT linear gap `[0x2000, 0x8000)`.
    let wrapping = BarrierWindow::from_lo_len(0x8000, 0x2000usize.wrapping_sub(0x8000));
    assert!(!wrapping.covers(0x2000));
    assert!(!wrapping.covers(0x7ff8));
    assert!(wrapping.covers(0x1ff8));
    assert!(wrapping.covers(0x8000));

    // Linear span inside the excluded gap `[0x3000, 0x4000)`:
    // right sub-gap `[0x4000, 0x8000)` (size 0x4000) is larger than left
    // `[0x2000, 0x3000)` (size 0x1000), so `[0x4000, 0x8000)` stays excluded
    // while both `wrapping` and `[0x3000, 0x4000)` are covered.
    let inside = BarrierWindow::span(0x3000, 0x4000);
    let merged = wrapping.union_with_linear(inside);
    assert!(merged.contains_window(wrapping));
    assert!(merged.contains_window(inside));
    assert!(merged.covers(0x3000));
    assert!(merged.covers(0x3ff8));
    assert!(!merged.covers(0x4000));
    assert!(!merged.covers(0x7ff8));

    // Linear span covering the entire excluded gap yields `BarrierWindow::ALL`.
    let full_gap = BarrierWindow::span(0x2000, 0x8000);
    assert_eq!(wrapping.union_with_linear(full_gap), BarrierWindow::ALL);
}
