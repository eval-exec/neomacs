//! Deterministic regression rows proving `[dump_addr_lo, dump_addr_hi)` is
//! only a bounding-box fast reject, never an exact mapped-ownership predicate.
//!
//! When multiple non-contiguous mapped objects are registered via
//! `register_mapped_*`, ordinary heap-owned objects can allocate in the gap
//! between them (`dump_addr_lo <= addr < dump_addr_hi`). Every ownership,
//! write-barrier, marking, and marker-unchain site must classify those
//! bracketed heap objects as owned, never mapped.

use super::*;
use crate::heap_types::LispString;
use crate::tagged::header::{FloatObj, HashTableObj, StringObj, VecLikeHeader, VectorObj};
use crate::value::scratch_bridge::{
    push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
};
use crate::value::{HashKey, HashTableTest, LispHashTable};

struct ScratchRoots(usize);
impl ScratchRoots {
    fn new() -> Self {
        Self(save_scratch_gc_roots())
    }
    fn keep(&self, value: TaggedValue) {
        push_scratch_gc_root(value);
    }
}
impl Drop for ScratchRoots {
    fn drop(&mut self) {
        restore_scratch_gc_roots(self.0);
    }
}

fn heap_with_generations(on: bool) -> TaggedHeap {
    let mut heap = TaggedHeap::new();
    // SAFETY: serial test heap exclusively owned by the test thread.
    unsafe { heap.set_generational_enabled(on) };
    // SAFETY: serial test heap exclusively owned by the test thread.
    unsafe { heap.publish_barrier_window() };
    heap
}

fn minor(heap: &mut TaggedHeap, roots: &[TaggedValue]) {
    heap.begin_minor_collection_for_test().unwrap();
    for &root in roots {
        heap.seed_root(root);
    }
    heap.complete_minor_collection_for_test();
    heap.finish_incremental_sweep_now_for_test();
}

/// Allocate interleaved objects (crossing arena-page/cons-block boundaries when
/// needed) from `bracket_heap` and `heap` until two `bracket_heap` objects
/// `(lo, hi)` strictly bracket at least `need` distinct `heap` objects
/// (`lo < obj < hi`). Using the exact same allocator/size-class on both heaps
/// makes bracketing deterministic across glibc, musl, and xzone.
fn find_bracket<F>(
    bracket_heap: &mut TaggedHeap,
    heap: &mut TaggedHeap,
    mut alloc: F,
    addr_of: fn(TaggedValue) -> usize,
    need: usize,
) -> (TaggedValue, TaggedValue, Vec<TaggedValue>)
where
    F: FnMut(&mut TaggedHeap) -> TaggedValue,
{
    let mut candidates = Vec::new();
    let mut owned = Vec::new();
    let mut last_bracket_page: Option<usize> = None;
    for round in 0..16 {
        // On round 0 allocate a small batch (immediately brackets boxed objects);
        // on later rounds also force a new 64 KiB arena page / cons block on
        // `bracket_heap` so page-allocated objects bracket cleanly too.
        let batch = if round == 0 { 32 } else { 4 };
        for _ in 0..batch {
            let b = alloc(bracket_heap);
            last_bracket_page = Some(addr_of(b) >> 16);
            candidates.push(b);
            owned.push(alloc(heap));
        }
        if round > 0 {
            let start_page = last_bracket_page;
            for _ in 0..4096 {
                let b = alloc(bracket_heap);
                let page = addr_of(b) >> 16;
                if Some(page) != start_page {
                    last_bracket_page = Some(page);
                    candidates.push(b);
                    break;
                }
            }
        }
        candidates.sort_by_key(|&v| addr_of(v));
        let lo = candidates[0];
        let hi = *candidates.last().expect("non-empty candidates");
        let lo_a = addr_of(lo);
        let hi_a = addr_of(hi);
        let inside: Vec<TaggedValue> = owned
            .iter()
            .copied()
            .filter(|&v| {
                let a = addr_of(v);
                a > lo_a && a < hi_a
            })
            .collect();
        if inside.len() >= need {
            return (lo, hi, inside);
        }
    }
    panic!("could not deterministically bracket {need} owned heap objects");
}

#[test]
fn bracketed_young_and_live_boxed_tables_are_not_misclassified_as_mapped() {
    // Declare `bracket_heap` BEFORE `heap` so its mapped shells strictly outlive `heap`.
    let mut bracket_heap = TaggedHeap::new();
    let mut heap = heap_with_generations(true);
    set_tagged_heap(&mut heap);

    let (lo, hi, inside) = find_bracket(
        &mut bracket_heap,
        &mut heap,
        |h| h.alloc_hash_table(LispHashTable::new(HashTableTest::Eq)),
        |v| v.as_veclike_ptr().expect("table ptr") as usize,
        2,
    );
    let live_young = inside[0];
    let dead_young = inside[1];

    let lo_ptr = lo
        .as_veclike_ptr()
        .unwrap()
        .cast_mut()
        .cast::<VecLikeHeader>();
    let hi_ptr = hi
        .as_veclike_ptr()
        .unwrap()
        .cast_mut()
        .cast::<VecLikeHeader>();
    // SAFETY: `lo_ptr` and `hi_ptr` belong to `bracket_heap`, which outlives `heap`.
    unsafe {
        heap.register_mapped_veclike_object(lo_ptr, size_of::<HashTableObj>());
        heap.register_mapped_veclike_object(hi_ptr, size_of::<HashTableObj>());
    }

    let live_addr = live_young.as_veclike_ptr().unwrap() as usize;
    let dead_addr = dead_young.as_veclike_ptr().unwrap() as usize;
    assert!(
        live_addr >= heap.dump_addr_lo && live_addr < heap.dump_addr_hi,
        "live_young must sit inside [dump_addr_lo, dump_addr_hi)"
    );
    assert!(
        dead_addr >= heap.dump_addr_lo && dead_addr < heap.dump_addr_hi,
        "dead_young must sit inside [dump_addr_lo, dump_addr_hi)"
    );
    assert!(
        !heap.owner_is_mapped(live_young),
        "bracketed owned live_young table must not be classified as mapped"
    );
    assert!(
        !heap.owner_is_mapped(dead_young),
        "bracketed owned dead_young table must not be classified as mapped"
    );

    // Mutate BOTH young tables through the real write barrier.
    let live_child = heap.alloc_cons(TaggedValue::fixnum(111), TaggedValue::NIL);
    let dead_child = heap.alloc_cons(TaggedValue::fixnum(222), TaggedValue::NIL);
    crate::tagged::mutate::with_hash_table_mut(live_young, |ht| {
        ht.insert(HashKey::Int(1), TaggedValue::fixnum(1), live_child);
    });
    crate::tagged::mutate::with_hash_table_mut(dead_young, |ht| {
        ht.insert(HashKey::Int(2), TaggedValue::fixnum(2), dead_child);
    });

    // Neither young table may enter `r_mapped_seen` or `mapped_remembered`.
    assert!(
        !heap
            .current_mutator_gc()
            .r_mapped_seen
            .contains(&dead_young.bits()),
        "bracketed young dead table must not enter r_mapped_seen"
    );
    assert!(
        !heap
            .current_mutator_gc()
            .r_mapped_seen
            .contains(&live_young.bits()),
        "bracketed young live table must not enter r_mapped_seen"
    );

    // Minor GC keeping ONLY `live_young` rooted:
    // (a) `live_young` must be marked and survive (not dropped by `mark_value` bounding-box).
    // (b) `dead_young` must be swept and must NOT be in `mapped_remembered`.
    let roots = ScratchRoots::new();
    roots.keep(live_young);
    minor(&mut heap, &[live_young]);

    assert!(
        heap.owns_heap_value_for_test(live_young),
        "(a) live bracketed table must survive minor GC"
    );
    assert!(
        !heap.owns_heap_value_for_test(dead_young),
        "(b) dead bracketed table must be swept by minor GC"
    );
    assert!(
        !heap.mapped_remembered.contains(&dead_young.bits()),
        "(b) swept dead bracketed table must never persist in mapped_remembered"
    );

    // Clobber freed malloc memory before running a full major GC that walks
    // `seed_mapped_remembered`.
    let _clobber: Vec<Box<[u8; 320]>> = (0..64).map(|_| Box::new([0xa5; 320])).collect();

    // Full major GC: must NOT UAF in `seed_mapped_remembered` and must keep `live_young` intact.
    heap.collect_rooted(std::iter::once(live_young));
    assert!(
        heap.owns_heap_value_for_test(live_young),
        "(c) live bracketed table must survive subsequent major GC"
    );
    let kept = live_young
        .as_hash_table()
        .expect("live_young intact after major GC")
        .data
        .get(&HashKey::Int(1))
        .copied()
        .expect("child entry intact after major GC");
    assert_eq!(kept.cons_car().as_fixnum(), Some(111));

    drop(roots);
    drop(heap);
    drop(bracket_heap);
}

#[test]
fn bracketed_live_arena_vector_string_float_and_cons_survive_gc() {
    let mut bracket_heap = TaggedHeap::new();
    let mut heap = heap_with_generations(true);
    set_tagged_heap(&mut heap);

    // 1. VectorObj (arena-allocated veclike)
    let (v_lo, v_hi, v_in) = find_bracket(
        &mut bracket_heap,
        &mut heap,
        |h| h.alloc_vector(vec![TaggedValue::fixnum(10)]),
        |v| v.as_veclike_ptr().expect("vec ptr") as usize,
        2,
    );
    let live_vec = v_in[0];
    let dead_vec = v_in[1];

    // 2. StringObj (arena-allocated string)
    let (s_lo, s_hi, s_in) = find_bracket(
        &mut bracket_heap,
        &mut heap,
        |h| h.alloc_string(LispString::from_utf8("bracketed-string")),
        |v| v.gc_string_ptr().expect("str ptr") as usize,
        2,
    );
    let live_str = s_in[0];
    let dead_str = s_in[1];

    // 3. FloatObj (arena-allocated float)
    let (f_lo, f_hi, f_in) = find_bracket(
        &mut bracket_heap,
        &mut heap,
        |h| h.alloc_float(3.25),
        |v| v.as_float_ptr().expect("float ptr") as usize,
        2,
    );
    let live_flt = f_in[0];
    let dead_flt = f_in[1];

    // 4. ConsCell (block-allocated cons)
    let (c_lo, c_hi, c_in) = find_bracket(
        &mut bracket_heap,
        &mut heap,
        |h| h.alloc_cons(TaggedValue::fixnum(42), TaggedValue::NIL),
        |v| v.gc_cons_ptr() as usize,
        2,
    );
    let live_cons = c_in[0];
    let dead_cons = c_in[1];

    // SAFETY: all bracket shells belong to `bracket_heap`, which outlives `heap`.
    unsafe {
        heap.register_mapped_veclike_object(
            v_lo.as_veclike_ptr()
                .unwrap()
                .cast_mut()
                .cast::<VecLikeHeader>(),
            size_of::<VectorObj>(),
        );
        heap.register_mapped_veclike_object(
            v_hi.as_veclike_ptr()
                .unwrap()
                .cast_mut()
                .cast::<VecLikeHeader>(),
            size_of::<VectorObj>(),
        );
        heap.register_mapped_string_object(
            s_lo.gc_string_ptr().unwrap() as *mut StringObj,
            size_of::<StringObj>(),
        );
        heap.register_mapped_string_object(
            s_hi.gc_string_ptr().unwrap() as *mut StringObj,
            size_of::<StringObj>(),
        );
        heap.register_mapped_float_range(f_lo.as_float_ptr().unwrap() as *mut FloatObj, 1);
        heap.register_mapped_float_range(f_hi.as_float_ptr().unwrap() as *mut FloatObj, 1);
        heap.register_mapped_cons_range(c_lo.gc_cons_ptr() as *mut ConsCell, 1);
        heap.register_mapped_cons_range(c_hi.gc_cons_ptr() as *mut ConsCell, 1);
    }

    for &(label, obj) in &[
        ("live_vec", live_vec),
        ("dead_vec", dead_vec),
        ("live_str", live_str),
        ("dead_str", dead_str),
        ("live_flt", live_flt),
        ("dead_flt", dead_flt),
        ("live_cons", live_cons),
        ("dead_cons", dead_cons),
    ] {
        let addr = TaggedHeap::value_heap_addr(obj).unwrap();
        assert!(
            addr >= heap.dump_addr_lo && addr < heap.dump_addr_hi,
            "{label} must sit inside [dump_addr_lo, dump_addr_hi)"
        );
        assert!(
            !heap.owner_is_mapped(obj),
            "{label} must not be classified as mapped"
        );
    }

    // Mutate dead young vector and dead young cons via real write barriers.
    let tmp = heap.alloc_cons(TaggedValue::fixnum(99), TaggedValue::NIL);
    crate::tagged::mutate::set_vector_slot(dead_vec, 0, tmp);
    dead_cons.set_car(tmp);
    assert!(
        !heap
            .current_mutator_gc()
            .r_mapped_seen
            .contains(&dead_vec.bits())
    );
    assert!(
        !heap
            .current_mutator_gc()
            .r_mapped_seen
            .contains(&dead_cons.bits())
    );

    // Keep live ones rooted across minor + major GC.
    let live_roots = [live_vec, live_str, live_flt, live_cons];
    let roots = ScratchRoots::new();
    for &r in &live_roots {
        roots.keep(r);
    }
    minor(&mut heap, &live_roots);
    heap.collect_rooted(live_roots.iter().copied());

    assert!(heap.owns_heap_value_for_test(live_vec), "live_vec survives");
    assert!(heap.owns_heap_value_for_test(live_str), "live_str survives");
    assert!(heap.owns_heap_value_for_test(live_flt), "live_flt survives");
    assert_eq!(
        live_vec.as_vector_data().unwrap().at(0).as_fixnum(),
        Some(10)
    );
    assert_eq!(
        live_str.as_lisp_string().unwrap().as_utf8_str(),
        Some("bracketed-string")
    );
    assert_eq!(live_flt.as_float(), Some(3.25));
    assert_eq!(live_cons.cons_car().as_fixnum(), Some(42));

    assert!(!heap.mapped_remembered.contains(&dead_vec.bits()));
    assert!(!heap.mapped_remembered.contains(&dead_cons.bits()));

    drop(roots);
    drop(heap);
    drop(bracket_heap);
}

#[test]
fn bracketed_live_heap_object_survives_premarked_gray_queue_filter() {
    let mut bracket_heap = TaggedHeap::new();
    let mut heap = heap_with_generations(false);
    set_tagged_heap(&mut heap);

    let (lo, hi, inside) = find_bracket(
        &mut bracket_heap,
        &mut heap,
        |h| h.alloc_vector(vec![TaggedValue::fixnum(77)]),
        |v| v.as_veclike_ptr().expect("vec ptr") as usize,
        1,
    );
    let live_child = inside[0];

    // Store `live_child` inside `lo` (a mapped vector!) so the pre-marked first
    // cycle discovers `live_child` via `trace_veclike` + `drop_image_values_from_gray_queue`.
    unsafe {
        let lo_vec = lo.as_veclike_ptr().unwrap().cast_mut().cast::<VectorObj>();
        (&mut *lo_vec).data[0] = live_child;
        heap.register_mapped_veclike_object(lo_vec.cast::<VecLikeHeader>(), size_of::<VectorObj>());
        heap.register_mapped_veclike_object(
            hi.as_veclike_ptr()
                .unwrap()
                .cast_mut()
                .cast::<VecLikeHeader>(),
            size_of::<VectorObj>(),
        );
    }

    let addr = live_child.as_veclike_ptr().unwrap() as usize;
    assert!(addr >= heap.dump_addr_lo && addr < heap.dump_addr_hi);
    assert!(!heap.owner_is_mapped(live_child));

    // Full first-cycle collection with pre-marked mapped image:
    // `drop_image_values_from_gray_queue` must NOT drop `live_child` even
    // though its address lies inside `[dump_addr_lo, dump_addr_hi)`.
    heap.collect_rooted(std::iter::empty());
    assert!(
        heap.owns_heap_value_for_test(live_child),
        "live_child reachable from mapped vector must survive pre-marked first cycle"
    );
    assert_eq!(
        live_child.as_vector_data().unwrap().at(0).as_fixnum(),
        Some(77)
    );

    drop(heap);
    drop(bracket_heap);
}

#[test]
fn mapped_address_ranges_coalesce_and_concurrent_snapshot_matches_exactness() {
    let mut ranges = mapped_spans::MappedAddressRanges::new();
    // Two non-contiguous spans with a hole `[0x2000, 0x4000)`.
    ranges.insert(0x1000, 0x1000);
    assert!(ranges.concurrent_snapshot().is_none());
    ranges.insert(0x4000, 0x1000);
    let snap = ranges
        .concurrent_snapshot()
        .expect("non-contiguous spans must publish exact snapshot");
    assert!(ranges.contains_in_bounds(0x1000));
    assert!(ranges.contains_in_bounds(0x1fff));
    assert!(!ranges.contains_in_bounds(0x2000));
    assert!(!ranges.contains_in_bounds(0x3fff));
    assert!(ranges.contains_in_bounds(0x4000));
    assert!(mapped_spans::MappedAddressRanges::contains_in_slice(
        &snap, 0x1800
    ));
    assert!(!mapped_spans::MappedAddressRanges::contains_in_slice(
        &snap, 0x3000
    ));
    assert!(mapped_spans::MappedAddressRanges::contains_in_slice(
        &snap, 0x4800
    ));

    // Registering a contiguous backing covering both collapses back to 1 span (zero-alloc snapshot).
    ranges.insert(0x1000, 0x4000);
    assert!(ranges.concurrent_snapshot().is_none());
    assert!(ranges.contains_in_bounds(0x3000));
}
