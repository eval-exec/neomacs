//! BOOL-VECTOR ARENA: packed bool-vectors (`BoolVectorObj`) live in 64-byte
//! `ObjectArena` slots (1024 slots/page), storing up to 128 bits (`<= 2` words,
//! covering every 128-bit GNU category set) inline with zero secondary heap
//! allocation and spilling `> 128`-bit payloads to `Box<[u64]>`.

use super::*;
use crate::boolvec::{
    bool_vector_fill, bool_vector_from_bits, bool_vector_from_bytes, bool_vector_from_u128,
    bool_vector_ref_value, bool_vector_set, builtin_bool_vector_exclusive_or,
    builtin_bool_vector_intersection, builtin_bool_vector_not, builtin_bool_vector_set_difference,
    builtin_bool_vector_union, copy_bool_vector, nreverse_bool_vector,
};

fn bv_ptr(v: TaggedValue) -> *const u8 {
    v.as_veclike_ptr().unwrap() as *const u8
}

fn bv_obj(v: TaggedValue) -> &'static BoolVectorObj {
    // SAFETY: caller passes a live bool-vector owned by the active test heap.
    unsafe { &*(v.as_veclike_ptr().expect("a bool-vector value") as *const BoolVectorObj) }
}

fn pattern_words(nbits: usize, seed: u64) -> Vec<u64> {
    let nwords = BoolVectorObj::words_for(nbits);
    let mut words = Vec::with_capacity(nwords);
    for idx in 0..nwords {
        words.push(
            seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ (idx as u64 + 1).wrapping_mul(0x55aa_55aa_55aa_55aa),
        );
    }
    if let Some(last) = words.last_mut() {
        *last &= BoolVectorObj::last_word_mask(nbits);
    }
    words
}

fn bv_layout(heap: &mut TaggedHeap) -> ArenaLayoutStats {
    heap.close_alloc_regions();
    heap.layout_stats()
        .arenas
        .into_iter()
        .find(|arena| arena.class == "bool-vector")
        .expect("layout stats report the bool-vector class")
}

fn run_concurrent_cycle(heap: &mut TaggedHeap, roots: &[TaggedValue]) {
    heap.concurrent_begin();
    for &root in roots {
        heap.seed_root(root);
    }
    heap.launch_concurrent_mark();
    finish_concurrent_cycle(heap, roots);
}

fn finish_concurrent_cycle(heap: &mut TaggedHeap, roots: &[TaggedValue]) {
    while !heap.concurrent_mark_done() {
        std::thread::yield_now();
    }
    heap.join_concurrent_mark();
    heap.reseed_runtime_and_remembered_roots();
    for &root in roots {
        heap.seed_root(root);
    }
    let bytes_before = heap.live_bytes();
    heap.incremental_drain_all();
    heap.incremental_finish_for_test(bytes_before, std::time::Instant::now());
    heap.finish_incremental_sweep_now_for_test();
    assert!(!heap.sweep_in_progress());
}

#[test]
fn bool_vector_obj_fits_64b_slot_and_splits_inline_and_spill() {
    crate::test_utils::init_test_tracing();
    assert!(
        size_of::<BoolVectorObj>() <= 56,
        "BoolVectorObj outgrew its 64B slot"
    );
    assert_eq!(<BoolVectorObj as PagedObject>::SLOT_BYTES, 64);
    assert_eq!(BOOL_VECTOR_PAGE_SLOTS, 1024);
    assert!(
        std::mem::needs_drop::<BoolVectorObj>(),
        "spilled BoolVectorObj owns Box<[u64]>: the sweep must drop_in_place it",
    );

    let mut heap = TestHeap::new();

    for (idx, nbits) in [0usize, 1, 63, 64, 65, 127, 128, 129, 130, 192, 256, 1024]
        .into_iter()
        .enumerate()
    {
        let mut raw = pattern_words(nbits, (idx as u64) + 1);
        // Set upper spare bits before construction to prove masking on both paths.
        if let Some(last) = raw.last_mut() {
            *last |= !BoolVectorObj::last_word_mask(nbits);
        }
        let expected = pattern_words(nbits, (idx as u64) + 1);

        let via_vec = heap.alloc_bool_vector(nbits, raw.clone());
        let via_slice = heap.alloc_bool_vector_from_slice(nbits, &raw);
        for v in [via_vec, via_slice] {
            let obj = bv_obj(v);
            assert_eq!(obj.nbits, nbits);
            assert_eq!(obj.words(), expected.as_slice());
            let expected_inline = nbits <= BoolVectorObj::INLINE_BITS;
            assert_eq!(obj.is_inline(), expected_inline, "nbits={nbits}");
            let expected_spill = if expected_inline {
                0
            } else {
                BoolVectorObj::words_for(nbits) * size_of::<u64>()
            };
            assert_eq!(obj.spill_bytes(), expected_spill, "nbits={nbits}");
            let accounted =
                unsafe { TaggedHeap::object_bytes_from_header(bv_ptr(v) as *const GcHeader) };
            assert_eq!(accounted, size_of::<BoolVectorObj>() + expected_spill);
        }
    }

    let layout = bv_layout(&mut heap);
    assert_eq!(layout.allocated_slots, 24);
    // 5 spilled lengths (129->3w, 130->3w, 192->3w, 256->4w, 1024->16w) x 2 allocs
    let expected_payload = (3 + 3 + 3 + 4 + 16) * 2 * size_of::<u64>();
    assert_eq!(layout.payload_logical_bytes, expected_payload);
    assert_eq!(layout.payload_capacity_bytes, expected_payload);
    assert_eq!(layout.owned_payloads, 10);
    heap.assert_object_arenas_coherent();
}

#[test]
fn bool_vector_page_span_oracle_freed_slot_exactness() {
    crate::test_utils::init_test_tracing();
    let mut heap = TaggedHeap::new();
    set_tagged_heap(&mut heap);

    let keep_inline = heap.alloc_bool_vector_from_slice(128, &[0x1111, 0x2222]);
    let dead_spilled = heap.alloc_bool_vector(256, vec![1, 2, 3, 4]);
    let keep_spilled = heap.alloc_bool_vector(129, vec![u64::MAX, u64::MAX, 1]);
    let dead_addr = bv_ptr(dead_spilled) as usize;
    assert!(heap.bool_vector_arena.owns(bv_ptr(dead_spilled)));

    let bignum = heap.alloc_bignum(Integer::from(1u64 << 62));
    let record = heap.alloc_record(vec![TaggedValue::fixnum(1); 4]);
    let boxed = heap.alloc_timer(7);
    heap.collect_rooted([keep_inline, keep_spilled, bignum, record, boxed].into_iter());

    let live_addr = bv_ptr(keep_inline) as usize;
    assert!(heap.bool_vector_arena.owns(live_addr as *const u8));
    assert!(heap.owns_non_cons_object(live_addr as *const u8));
    assert!(heap.owns_veclike_object(live_addr as *const u8));
    assert!(!heap.bool_vector_arena.owns(dead_addr as *const u8));
    assert!(!heap.owns_non_cons_object(dead_addr as *const u8));
    assert!(!heap.bool_vector_arena.owns((live_addr + 8) as *const u8));
    assert!(!heap.bool_vector_arena.owns((live_addr + 1) as *const u8));
    let page_base =
        ObjectPage::<BoolVectorObj>::page_base_for_ptr(live_addr as *const BoolVectorObj);
    let beyond_bump =
        page_base + (BOOL_VECTOR_PAGE_SLOTS - 12) * <BoolVectorObj as PagedObject>::SLOT_BYTES;
    assert!(!heap.bool_vector_arena.owns(beyond_bump as *const u8));

    // Same-stride sibling arenas (bignum, record) and boxed veclikes never collide.
    let bg_addr = bignum.as_veclike_ptr().unwrap() as usize;
    assert!(!heap.bool_vector_arena.owns(bg_addr as *const u8));
    assert!(!heap.bignum_arena.owns(live_addr as *const u8));
    let r_addr = record.as_veclike_ptr().unwrap() as usize;
    assert!(!heap.bool_vector_arena.owns(r_addr as *const u8));
    assert!(!heap.record_arena.owns(live_addr as *const u8));
    let t_addr = boxed.as_veclike_ptr().unwrap() as usize;
    assert!(!heap.bool_vector_arena.owns(t_addr as *const u8));
    assert!(heap.owns_veclike_object(t_addr as *const u8));

    assert_eq!(bv_obj(keep_inline).words(), &[0x1111, 0x2222]);
    assert_eq!(bv_obj(keep_spilled).words(), &[u64::MAX, u64::MAX, 1]);
    heap.assert_object_arenas_coherent();
}

#[test]
fn bool_vector_alloc_leaves_registry_untouched() {
    crate::test_utils::init_test_tracing();
    let mut heap = TaggedHeap::new();
    set_tagged_heap(&mut heap);

    let addrs_before = heap.non_cons_object_addrs.len();
    let list_before = heap.all_objects;
    let mut keep = Vec::new();
    for i in 0..10_000u64 {
        let v = if i % 2 == 0 {
            heap.alloc_bool_vector_from_slice(128, &[i, !i])
        } else {
            heap.alloc_bool_vector(200, vec![i, !i, i ^ 0x5555, 0x7f])
        };
        if i % 1000 == 0 {
            keep.push((i, v));
        }
    }
    assert_eq!(heap.non_cons_object_addrs.len(), addrs_before);
    assert_eq!(
        heap.all_objects, list_before,
        "no bool-vector joined all_objects"
    );
    assert_eq!(heap.bool_vector_arena.pages.len(), 10);

    heap.collect_rooted(keep.iter().map(|(_, v)| *v));
    for &(i, v) in &keep {
        assert_eq!(bv_obj(v).nbits, 128);
        assert_eq!(bv_obj(v).words(), &[i, !i]);
    }
    assert_eq!(heap.non_cons_object_addrs.len(), addrs_before);
    heap.assert_object_arenas_coherent();
}

#[test]
fn bool_vector_slot_reuse_and_page_release() {
    crate::test_utils::init_test_tracing();
    let mut heap = TaggedHeap::new();
    set_tagged_heap(&mut heap);

    let live_before = LIVE_BOOL_VECTOR_PAGES.load(Ordering::Relaxed);
    let n = 3 * BOOL_VECTOR_PAGE_SLOTS;
    let mut all = Vec::with_capacity(n);
    for i in 0..n {
        let v = if i % 3 == 0 {
            heap.alloc_bool_vector(256, vec![i as u64, 1, 2, 3])
        } else {
            heap.alloc_bool_vector_from_slice(128, &[i as u64, (i as u64) << 1])
        };
        all.push(v);
    }
    assert_eq!(heap.bool_vector_arena.pages.len(), 3);
    assert!(LIVE_BOOL_VECTOR_PAGES.load(Ordering::Relaxed) >= live_before + 3);

    // Keep only one slot on page 0; pages 1 and 2 become completely empty.
    let anchor = all[0];
    heap.collect_rooted(std::iter::once(anchor));
    assert_eq!(heap.bool_vector_arena.pages.len(), 1);
    assert_eq!(bv_obj(anchor).nbits, 256);
    assert_eq!(bv_obj(anchor).words(), &[0, 1, 2, 3]);

    // Refill freed slots on page 0 with alternating spilled and inline objects
    // to prove reused slot bytes are cleanly overwritten in both directions.
    let mut reused = vec![anchor];
    for i in 1..BOOL_VECTOR_PAGE_SLOTS {
        let v = if i % 2 == 0 {
            heap.alloc_bool_vector_from_slice(128, &[i as u64, 0xdead_beef])
        } else {
            heap.alloc_bool_vector(192, vec![i as u64, 0xfeed_face, 0xcafe_babe])
        };
        reused.push(v);
    }
    assert_eq!(
        heap.bool_vector_arena.pages.len(),
        1,
        "freed slots on page 0 must be reused before allocating a second page"
    );
    heap.collect_rooted(reused.iter().copied());
    for (i, &v) in reused.iter().enumerate().skip(1) {
        if i % 2 == 0 {
            assert!(bv_obj(v).is_inline());
            assert_eq!(bv_obj(v).words(), &[i as u64, 0xdead_beef]);
        } else {
            assert!(!bv_obj(v).is_inline());
            assert_eq!(bv_obj(v).words(), &[i as u64, 0xfeed_face, 0xcafe_babe]);
        }
    }
    heap.assert_object_arenas_coherent();
    drop(heap);
    assert_eq!(
        LIVE_BOOL_VECTOR_PAGES.load(Ordering::Relaxed),
        live_before,
        "heap teardown must release all bool-vector arena pages"
    );
}

#[test]
fn bool_vector_concurrent_gc_survival_reclaim_and_leaf_claim() {
    crate::test_utils::init_test_tracing();
    knobs::set_concurrent_claims_for_test(Some(true));
    knobs::set_chunk_map_for_test(Some(true));
    let mut heap = TaggedHeap::new();
    knobs::set_concurrent_claims_for_test(None);
    knobs::set_chunk_map_for_test(None);
    set_tagged_heap(&mut heap);

    let mut spine = TaggedValue::fixnum(0);
    for i in 0..100_000 {
        spine = heap.alloc_cons(TaggedValue::fixnum(i), spine);
    }
    let pre_inline = heap.alloc_bool_vector_from_slice(128, &[0x1234, 0x5678]);
    let pre_spilled = heap.alloc_bool_vector(200, vec![11, 22, 33, 44]);
    let holder = heap.alloc_vector(vec![pre_inline, pre_spilled]);
    heap.collect_rooted([spine, holder].into_iter());
    assert!(heap.should_run_concurrent());

    heap.concurrent_begin();
    heap.seed_root(spine);
    heap.seed_root(holder);
    heap.launch_concurrent_mark();
    let born_black = heap.alloc_bool_vector_from_slice(128, &[0x9999, 0xaaaa]);
    let born_black_ptr = bv_ptr(born_black);
    finish_concurrent_cycle(&mut heap, &[spine, holder]);
    assert!(
        heap.owns_non_cons_object(born_black_ptr),
        "allocate-black bool-vector must survive its birth cycle",
    );
    assert_eq!(bv_obj(pre_inline).words(), &[0x1234, 0x5678]);
    assert_eq!(bv_obj(pre_spilled).words(), &[11, 22, 33, 44]);

    let idle_dead = heap.alloc_bool_vector(256, vec![1, 2, 3, 4]);
    let idle_dead_ptr = bv_ptr(idle_dead);
    heap.concurrent_begin();
    heap.seed_root(spine);
    heap.seed_root(holder);
    heap.seed_root(born_black);
    heap.launch_concurrent_mark();
    let mark_dead = heap.alloc_bool_vector(192, vec![5, 6, 7]);
    let mark_dead_ptr = bv_ptr(mark_dead);
    finish_concurrent_cycle(&mut heap, &[spine, holder, born_black]);
    assert!(
        !heap.owns_non_cons_object(idle_dead_ptr),
        "idle-born garbage bool-vector must be reclaimed by the next cycle",
    );
    assert!(
        heap.owns_non_cons_object(mark_dead_ptr),
        "mark-born garbage bool-vector floats through its birth cycle",
    );
    run_concurrent_cycle(&mut heap, &[spine, holder, born_black]);
    assert!(
        !heap.owns_non_cons_object(mark_dead_ptr),
        "mark-born garbage bool-vector must be reclaimed by the second cycle",
    );
    assert_eq!(bv_obj(born_black).words(), &[0x9999, 0xaaaa]);
    heap.assert_object_arenas_coherent();
}

/// Miri-focused boundary and arena-lifecycle check covering every inline/spill
/// edge (`0, 1, 63, 64, 65, 127, 128, 129, 130, 191, 192, 256, 513` bits),
/// every `boolvec` mutating and allocating operation (including `dest == a`
/// aliasing), and mixed inline <-> spilled slot reuse through sweep + drop.
#[test]
fn miri_bool_vector_inline_spill_boundary_and_arena_lifecycle() {
    let _heap = TestHeap::new();

    let lengths = [
        0usize, 1, 63, 64, 65, 127, 128, 129, 130, 191, 192, 256, 513,
    ];
    let mut live_roots = Vec::new();

    for (idx, &nbits) in lengths.iter().enumerate() {
        let words = pattern_words(nbits, (idx as u64) + 17);
        // Allocate through the installed TLS heap so Miri sees no aliasing
        // between a direct `&mut heap` reborrow and TLS `with_tagged_heap`.
        let a = TaggedValue::make_bool_vector_from_slice(nbits, &words);
        let b = copy_bool_vector(&a).expect("copy bool-vector");
        assert_eq!(bv_obj(a).nbits, nbits);
        assert_eq!(bv_obj(a).words(), bv_obj(b).words());
        assert_eq!(bv_obj(a).is_inline(), nbits <= BoolVectorObj::INLINE_BITS);
        assert_eq!(bv_obj(b).is_inline(), nbits <= BoolVectorObj::INLINE_BITS);

        // Mutate individual bits at boundaries without corrupting neighbors or trailing bits.
        if nbits > 0 {
            let mut positions = vec![0, nbits / 2, nbits - 1];
            positions.sort_unstable();
            positions.dedup();
            for pos in positions {
                let before = bool_vector_ref_value(&b, pos).unwrap().is_truthy();
                assert!(bool_vector_set(&b, pos, !before));
                assert_eq!(bool_vector_ref_value(&b, pos).unwrap().is_truthy(), !before);
                // Source `a` must remain untouched.
                assert_eq!(bool_vector_ref_value(&a, pos).unwrap().is_truthy(), before);
            }
            assert_eq!(
                bv_obj(b).words().last().copied().unwrap() & !BoolVectorObj::last_word_mask(nbits),
                0,
                "trailing bits must stay zero for nbits={nbits}",
            );
        }

        // Byte-order view across the 128/129 boundary.
        for byte_idx in 0..nbits.div_ceil(8) {
            let expected = (bv_obj(a).words()[byte_idx / 8] >> ((byte_idx % 8) * 8)) as u8;
            assert_eq!(bv_obj(a).byte(byte_idx), expected);
        }

        // Allocating + in-place (aliased `dest == a`) set operations.
        let un = builtin_bool_vector_union(a, b, TaggedValue::NIL).unwrap();
        let inter = builtin_bool_vector_intersection(a, b, TaggedValue::NIL).unwrap();
        let xor = builtin_bool_vector_exclusive_or(a, b, TaggedValue::NIL).unwrap();
        let diff = builtin_bool_vector_set_difference(a, b, TaggedValue::NIL).unwrap();
        let not_a = builtin_bool_vector_not(a, TaggedValue::NIL).unwrap();
        assert_eq!(bv_obj(un).is_inline(), nbits <= BoolVectorObj::INLINE_BITS);
        assert_eq!(
            bv_obj(not_a).is_inline(),
            nbits <= BoolVectorObj::INLINE_BITS
        );
        // Aliased destination (`dest == un`).
        let _ = builtin_bool_vector_exclusive_or(un, inter, un).unwrap();
        let _ = builtin_bool_vector_not(not_a, not_a).unwrap();
        assert_eq!(bv_obj(not_a).words(), bv_obj(a).words());

        // Fill & reverse in place on a fresh copy.
        let scratch = copy_bool_vector(&a).unwrap();
        assert!(bool_vector_fill(&scratch, true));
        assert!(nreverse_bool_vector(&scratch));
        if let Some(&last) = bv_obj(scratch).words().last() {
            assert_eq!(last, BoolVectorObj::last_word_mask(nbits));
        }

        // Constructors from bits / bytes / u128.
        let bits: Vec<bool> = (0..nbits).map(|k| k % 3 == 0).collect();
        let from_bits = bool_vector_from_bits(&bits);
        let bytes: Vec<u8> = (0..nbits.div_ceil(8))
            .map(|k| (k as u8).wrapping_mul(37))
            .collect();
        let from_bytes = bool_vector_from_bytes(nbits, &bytes);
        assert_eq!(bv_obj(from_bits).nbits, nbits);
        assert_eq!(bv_obj(from_bytes).nbits, nbits);
        if nbits <= 128 {
            let from_u128 = bool_vector_from_u128(nbits, 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
            assert!(bv_obj(from_u128).is_inline());
            assert_eq!(bv_obj(from_u128).spill_bytes(), 0);
        }

        // Root only `a` and `xor`; let `b`, `un`, `inter`, `diff`, `not_a`,
        // `scratch`, `from_bits`, `from_bytes` die so sweep drops both inline
        // and spilled slots cleanly.
        live_roots.push(a);
        live_roots.push(xor);
        let _ = (diff, from_bits, from_bytes);
    }

    // SAFETY: single-threaded Miri test owns the installed heap exclusively.
    unsafe {
        with_tagged_heap(|h| {
            h.collect_rooted(live_roots.iter().copied());
            h.assert_object_arenas_coherent();
        });
    }

    // Reuse freed slots in the opposite direction: allocate spilled into
    // formerly-inline slots and inline into formerly-spilled slots.
    let mut reused = Vec::new();
    for i in 0..32u64 {
        let spilled = TaggedValue::make_bool_vector(129, vec![i, !i, 1]);
        let inline = TaggedValue::make_bool_vector_from_slice(128, &[!i, i]);
        assert!(!bv_obj(spilled).is_inline());
        assert!(bv_obj(inline).is_inline());
        reused.push(spilled);
        reused.push(inline);
    }
    live_roots.extend(reused);
    // SAFETY: single-threaded Miri test owns the installed heap exclusively.
    unsafe {
        with_tagged_heap(|h| {
            h.collect_rooted(live_roots.iter().copied());
            h.assert_object_arenas_coherent();
            // Reclaim everything (dropping all remaining spilled Box<[u64]> payloads).
            h.collect_rooted(std::iter::empty());
            assert_eq!(h.bool_vector_arena.pages.len(), 0);
        });
    }
}

#[test]
fn bool_vector_slot_reuse_clears_stale_category_watched_bit() {
    let _heap = crate::tagged::gc::TestHeap::new();
    let table = TaggedValue::make_char_table(TaggedValue::NIL, TaggedValue::NIL, 0);
    // Keep one anchor alive so the arena page stays allocated across sweep.
    let anchor = TaggedValue::make_bool_vector_from_slice(128, &[1, 2]);
    let victim = TaggedValue::make_bool_vector_from_slice(128, &[0, 0]);
    let victim_ptr = victim.as_veclike_ptr().expect("victim veclike ptr");

    // Watching a category table containing `victim` sets CategoryWatched on
    // `victim`'s header and makes mutations invalidate category certificates.
    crate::chartab::char_table_set_char_direct(
        table,
        b'x' as i64,
        victim,
        crate::tagged::SymbolMode::Bare,
    );
    let (_, cert_before) = crate::tagged::collection_reads::capture(|| {
        let _ = crate::chartab::char_table_category_bit_runs(table, u128::MAX);
    });
    let cert_before = cert_before.expect("category read capture succeeds");
    assert!(
        bv_obj(victim).header.gc.is_category_watched(),
        "reading category table must mark victim bool-vector CategoryWatched"
    );
    assert!(cert_before.unchanged());
    victim
        .with_bool_vector_mut(|bv| bv.set(0, true))
        .expect("mutate watched victim");
    assert!(
        !cert_before.unchanged(),
        "mutating watched victim must bump category_watched_tick"
    );

    // Replace `victim` in the table with `anchor`, then collect so `victim`'s
    // arena slot is swept and returned to the page free list.
    crate::chartab::char_table_set_char_direct(
        table,
        b'x' as i64,
        anchor,
        crate::tagged::SymbolMode::Bare,
    );
    // SAFETY: single-threaded unit test owns the installed heap exclusively.
    unsafe {
        with_tagged_heap(|h| {
            h.collect_rooted([table, anchor].into_iter());
            h.assert_object_arenas_coherent();
        });
    }

    // Reallocate into the freed slot and establish a fresh category certificate
    // watching `table` (which holds `anchor`, NOT `reused`).
    let reused = TaggedValue::make_bool_vector_from_slice(128, &[0, 0]);
    assert_eq!(
        reused.as_veclike_ptr().expect("reused veclike ptr"),
        victim_ptr,
        "arena free list must reuse the swept slot"
    );
    assert!(
        !bv_obj(reused).header.gc.is_category_watched(),
        "slot reuse must clear stale CategoryWatched bit"
    );

    let (_, cert_after) = crate::tagged::collection_reads::capture(|| {
        let _ = crate::chartab::char_table_category_bit_runs(table, u128::MAX);
    });
    let cert_after = cert_after.expect("post-reuse category read capture succeeds");
    assert!(cert_after.unchanged());
    reused
        .with_bool_vector_mut(|bv| bv.set(1, true))
        .expect("mutate unwatched reused bool-vector");
    assert!(
        cert_after.unchanged(),
        "mutating unwatched reused slot must NOT bump category_watched_tick"
    );
}

#[test]
fn miri_bool_vector_concurrent_leaf_claim_and_payload_mut_no_header_aliasing() {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Pass raw `GcHeader` pointers to a simulated GC worker thread performing
    // concurrent `mark_claim_at` swaps while the mutator thread mutates the
    // payload via `with_bool_vector_mut` (`BoolVectorMut`).
    #[derive(Clone, Copy)]
    struct HeaderPtr(*const GcHeader);
    // SAFETY: `GcHeader::mark_claim_at` performs an atomic swap on
    // `header.gc.marked`, and the objects stay live for the entire scoped run.
    unsafe impl Send for HeaderPtr {}
    unsafe impl Sync for HeaderPtr {}
    impl HeaderPtr {
        unsafe fn claim(self, parity: MarkParity) {
            // SAFETY: caller guarantees the object stays live for the call;
            // `mark_claim_at` touches only the atomic `header.gc.marked` byte.
            let _ = unsafe { (*self.0).mark_claim_at(parity) };
        }
    }

    let _heap = crate::tagged::gc::TestHeap::new();
    let inline = TaggedValue::make_bool_vector_from_slice(128, &[0, 0]);
    let spilled = TaggedValue::make_bool_vector(256, vec![0; 4]);
    assert!(bv_obj(inline).is_inline());
    assert!(!bv_obj(spilled).is_inline());

    let inline_hdr = HeaderPtr(inline.as_veclike_ptr().unwrap().cast::<GcHeader>());
    let spilled_hdr = HeaderPtr(spilled.as_veclike_ptr().unwrap().cast::<GcHeader>());
    let barrier = Barrier::new(2);
    let done = AtomicBool::new(false);

    std::thread::scope(|scope| {
        let gc_worker = scope.spawn(|| {
            barrier.wait();
            let mut iter = 0usize;
            while !done.load(Ordering::Acquire) || iter < 8 {
                let parity = if iter % 2 == 0 {
                    MarkParity::One
                } else {
                    MarkParity::Two
                };
                // SAFETY: both arena bool-vectors remain live until after
                // `thread::scope` joins.
                unsafe {
                    inline_hdr.claim(parity);
                    spilled_hdr.claim(parity);
                }
                iter += 1;
                std::thread::yield_now();
            }
        });

        barrier.wait();
        for step in 0..32usize {
            inline
                .with_bool_vector_mut(|bv| {
                    bv.set(step % bv.nbits(), step % 2 == 0);
                    bv.words_mut()[0] ^= 1u64 << (step % 64);
                    bv.clear_trailing_bits();
                })
                .expect("inline bool-vector mut");
            spilled
                .with_bool_vector_mut(|bv| {
                    bv.set((step * 7) % bv.nbits(), step % 3 == 0);
                    bv.words_mut()[3] ^= 1u64 << (step % 64);
                    bv.clear_trailing_bits();
                })
                .expect("spilled bool-vector mut");
            std::thread::yield_now();
        }
        done.store(true, Ordering::Release);
        gc_worker.join().expect("GC worker thread must not panic");
    });
}
