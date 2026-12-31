use super::*;
use crate::tagged::gc::TestHeap;

fn collectable(name: &str) -> SymId {
    make_collectable_uninterned_symbol_with_name_value(TaggedValue::string(name))
}

fn is_free(id: SymId) -> bool {
    let registry = global_symbol_registry().read();
    registry.slot(id).is_none() && registry.collectable.free_ids.contains(&id)
}

#[test]
fn unreached_make_symbol_is_released_and_its_id_and_name_reused() {
    let mut heap = TestHeap::new();
    let heap_id = SymbolNameHeapId(heap.tagged_heap_identity());
    let name_span_before = name_span_total();
    let name = TaggedValue::string("reclaim-test-dead");
    let dead = make_collectable_uninterned_symbol_with_name_value(name);
    let name_word = SymbolNameObjectId::of(HeapNameWord::of(name));
    let rooted = |object: SymbolNameObjectId| {
        global_symbol_registry()
            .read()
            .name_value_roots
            .by_heap
            .get(&heap_id)
            .is_some_and(|roots| roots.contains_key(&object))
    };
    assert!(
        !rooted(name_word),
        "collectable HeapOnly make-symbol must not pin its name in name_value_roots"
    );
    assert_eq!(
        name_span_total(),
        name_span_before,
        "collectable HeapOnly make-symbol must not intern a permanent StringInterner atom"
    );
    let visible = resolve_lisp_visible_symbol_name(dead);
    assert_eq!(visible.text().as_bytes(), b"reclaim-test-dead");

    // While rooted, the symbol's HeapOnly StringObj name survives collection.
    heap.collect_rooted(std::iter::once(TaggedValue::from_sym_id(dead)));
    assert!(is_collectable_for_test(dead));
    let visible = resolve_lisp_visible_symbol_name(dead);
    assert_eq!(visible.text().as_bytes(), b"reclaim-test-dead");

    // Once unreachable, the symbol is condemned and its StringObj name is freed
    // in the same GC cycle without touching StringInterner or name_value_roots.
    heap.collect_rooted(std::iter::empty());
    assert!(!is_collectable_for_test(dead), "the cycle condemned it");
    assert_eq!(heap.release_unreached_symbols(|_| true), 1);
    assert_eq!(heap.released_symbol_count(), 1);
    assert!(is_free(dead), "the slot is released onto the free list");
    assert!(!rooted(name_word));
    assert_eq!(name_span_total(), name_span_before);

    // The next symbol allocated takes the freed id. Other tests share the
    // process registry, so pick the id under its lock.
    let mut registry = global_symbol_registry().write();
    let free = &mut registry.collectable.free_ids;
    let position = free.iter().position(|&id| id == dead).expect("still free");
    let last = free.len() - 1;
    free.swap(position, last);
    let name = registry.names.intern("reclaim-test-reborn");
    let reborn = registry.alloc_symbol(name, false, NewSymbolName::AtomOnly);
    assert_eq!(reborn, dead, "a released id is reused");
    assert_eq!(registry.resolve(reborn), "reclaim-test-reborn");
}

#[test]
fn reachable_permanent_and_late_born_symbols_survive() {
    let mut heap = TestHeap::new();
    let held = collectable("reclaim-test-held");
    let permanent = make_uninterned_symbol("reclaim-test-permanent");
    heap.collect_rooted(std::iter::once(TaggedValue::from_sym_id(held)));
    assert_eq!(heap.release_unreached_symbols(|_| true), 0);
    assert!(
        is_collectable_for_test(held),
        "a marked symbol stays collectable"
    );
    assert!(!is_collectable_for_test(permanent));
    assert_eq!(resolve_sym(permanent), "reclaim-test-permanent");

    // A symbol born after a cycle began was not in its snapshot: the cycle
    // keeps it even though nothing marked it.
    let cycle_start = symbol_birth_watermark();
    let late = collectable("reclaim-test-late");
    let mut lock = SymbolReclaimLock::acquire_for_gc(true);
    assert!(!lock.keep_all(), "expected uncontended condemn lock");
    let condemned: Vec<SymId> = lock
        .condemn_unmarked(heap.tagged_heap_identity(), cycle_start, |_| false)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    drop(lock);
    assert!(!condemned.contains(&late));
    assert!(is_collectable_for_test(late));
    // Nothing references what the direct call condemned; free it.
    release_unreached_symbols(heap.tagged_heap_identity(), &condemned);
}

#[test]
fn a_symbol_whose_cell_the_world_keeps_stays_allocated_and_is_not_condemned_again() {
    let mut heap = TestHeap::new();
    // Pinning before GC (as Obarray does for BLV/watcher/alias/constant) keeps
    // both the symbol and its name object alive across collection.
    let pinned = collectable("reclaim-test-pinned-cell");
    pin_collectable_symbol(pinned);
    assert!(
        !is_collectable_for_test(pinned),
        "a pinned symbol is permanent"
    );
    let mut name_roots = Vec::new();
    collect_symbol_name_gc_roots(&mut name_roots, heap.tagged_heap_identity());
    heap.collect_rooted(name_roots.into_iter());
    assert_eq!(heap.release_unreached_symbols(|_| true), 0);
    let visible = resolve_lisp_visible_symbol_name(pinned);
    assert_eq!(visible.text().as_bytes(), b"reclaim-test-pinned-cell");

    // Even if a custom World callback refuses a condemned HeapOnly symbol
    // after sweep, its SymId is never returned to free_ids, never condemned
    // again, stays Condemned without inventing an empty "" atom, and
    // `dump_symbol_table` safely emits a placeholder without dereferencing
    // its swept name. A refused ReaderAtom symbol (still Live) becomes
    // Permanent while keeping its exact name.
    let refused_heap = collectable("reclaim-test-refused-cell");
    let refused_reader = global_symbol_registry().write().intern_reader_name(
        LispString::from_utf8("reclaim-test-refused-reader"),
        ReaderSymbolKind::Uninterned(SymbolLifetime::Collectable),
    );
    let name_span_before_refuse = name_span_total();
    let mut name_roots = Vec::new();
    collect_symbol_name_gc_roots(&mut name_roots, heap.tagged_heap_identity());
    heap.collect_rooted(name_roots.into_iter());
    assert_eq!(
        heap.release_unreached_symbols(|id| id != refused_heap && id != refused_reader),
        0
    );
    assert!(!is_free(refused_heap));
    assert!(!is_collectable_for_test(refused_heap));
    assert!(
        global_symbol_registry().read().slot(refused_heap).is_none(),
        "refused HeapOnly symbol stays Condemned rather than being renamed to empty string"
    );
    assert_eq!(
        name_span_total(),
        name_span_before_refuse,
        "refused HeapOnly symbol must not intern an empty fallback atom"
    );
    assert!(!is_free(refused_reader));
    assert!(!is_collectable_for_test(refused_reader));
    assert_eq!(resolve_sym(refused_reader), "reclaim-test-refused-reader");
    let dumped = global_symbol_registry().read().dump_symbol_table();
    let (_, _, canonical) = dumped.into_parts();
    assert!(!canonical[refused_heap.0 as usize]);
    assert!(!canonical[refused_reader.0 as usize]);
    let mut name_roots = Vec::new();
    collect_symbol_name_gc_roots(&mut name_roots, heap.tagged_heap_identity());
    heap.collect_rooted(name_roots.into_iter());
    assert_eq!(heap.release_unreached_symbols(|_| true), 0);
}

#[test]
fn only_the_birth_heap_reclaims_and_a_foreign_name_read_pins() {
    let mut heap = TestHeap::new();
    let symbol = collectable("reclaim-test-foreign");
    let other = heap.tagged_heap_identity() + 1;
    let watermark = symbol_birth_watermark();
    let mut lock = SymbolReclaimLock::acquire_for_gc(true);
    assert!(!lock.keep_all());
    assert!(
        lock.condemn_unmarked(other, watermark, |_| false)
            .is_empty()
    );
    drop(lock);
    global_symbol_registry()
        .write()
        .pin_if_foreign(symbol, SymbolNameHeapId(other));
    assert!(!is_collectable_for_test(symbol));
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 0);
}

#[test]
fn heap_only_uninterned_symbols_leak_zero_atoms_and_round_trip_dump() {
    let mut heap = TestHeap::new();
    let name_span_before = name_span_total();
    let mut last_live = None;
    for i in 0..2_000usize {
        let s = TaggedValue::string(&format!("heap-only-soak-g{i}"));
        let sym = make_collectable_uninterned_symbol_with_name_value(s);
        let reader_sym = make_collectable_uninterned_reader_symbol(LispString::from_utf8(
            &format!("heap-only-soak-r{i}"),
        ));
        if i == 1_999 {
            last_live = Some((sym, reader_sym));
        }
        if i % 500 == 499 {
            let roots: Vec<_> = last_live
                .into_iter()
                .flat_map(|(a, b)| [TaggedValue::from_sym_id(a), TaggedValue::from_sym_id(b)])
                .collect();
            heap.collect_rooted(roots.into_iter());
            let _ = heap.release_unreached_symbols(|_| true);
        }
    }
    assert_eq!(
        name_span_total(),
        name_span_before,
        "2k unique HeapOnly make-symbol + #: reader symbols must leak 0 StringInterner atoms"
    );
    let (live_sym, live_reader) = last_live.expect("live symbols");
    let vis_sym = resolve_lisp_visible_symbol_name(live_sym);
    assert_eq!(vis_sym.text().as_bytes(), b"heap-only-soak-g1999");
    let vis_reader = resolve_lisp_visible_symbol_name(live_reader);
    assert_eq!(vis_reader.text().as_bytes(), b"heap-only-soak-r1999");
    // Dump with both live HeapOnly symbols and released holes.
    let dumped = global_symbol_registry().read().dump_symbol_table();
    let (names, symbol_names, canonical) = dumped.into_parts();
    assert!(!canonical[live_sym.0 as usize]);
    assert!(!canonical[live_reader.0 as usize]);
    assert_eq!(
        names[symbol_names[live_sym.0 as usize] as usize].as_bytes(),
        b"heap-only-soak-g1999"
    );
    assert_eq!(
        names[symbol_names[live_reader.0 as usize] as usize].as_bytes(),
        b"heap-only-soak-r1999"
    );
}

#[test]
fn reader_uninterned_symbols_are_collectable() {
    let mut heap = TestHeap::new();
    let read = make_collectable_uninterned_reader_symbol(LispString::from_unibyte_slice(
        b"reclaim-test-reader",
    ));
    assert!(is_collectable_for_test(read));
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 1);
    assert!(is_free(read));
}

#[test]
fn a_dump_keeps_the_position_of_a_released_slot() {
    let mut heap = TestHeap::new();
    let dead = collectable("reclaim-test-dumped");
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 1);
    let registry = global_symbol_registry().read();
    let dumped = registry.dump_symbol_table();
    let (_, symbol_names, canonical) = dumped.into_parts();
    assert_eq!(symbol_names.len(), registry.symbol_span());
    assert!(!canonical[dead.0 as usize]);
}

#[test]
fn qsbr_defers_free_list_reuse_while_export_pin_is_active() {
    let mut heap = TestHeap::new();
    let dead = collectable("reclaim-qsbr-gated");

    // Hold a G6 ExportEpochPin representing a concurrent native/export reader.
    let export_pin = heap.reclaim_registry().acquire_export_pin();

    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 1);
    assert!(
        !is_free(dead),
        "free-list reuse must be deferred while a G6 QSBR participant is pinned"
    );

    // Dropping the export pin allows QSBR epoch advance to return `dead` to free_ids.
    drop(export_pin);
    let _ = heap.reclaim_registry().try_advance_and_reclaim_orphans();
    assert!(
        is_free(dead),
        "released symbol id must enter free_ids once the QSBR grace period completes"
    );
}

#[test]
fn collectable_symbols_bypass_tls_caches_and_release_does_not_bump_epochs() {
    let mut heap = TestHeap::new();
    let dead = collectable("reclaim-no-tls-cache");

    // Exercise every TLS-cached reader on both this thread and a second thread.
    assert!(!is_canonical_id(dead));
    assert!(!is_keyword_id(dead));
    let _old_name_id = symbol_name_id(dead);
    assert_eq!(resolve_sym(dead), "reclaim-no-tls-cache");
    assert_eq!(
        resolve_sym_lisp_string(dead).as_bytes(),
        b"reclaim-no-tls-cache"
    );
    assert_eq!(
        resolve_lisp_visible_symbol_name(dead).text().as_bytes(),
        b"reclaim-no-tls-cache"
    );

    let peer_saw_old = std::thread::spawn(move || {
        assert!(!is_canonical_id(dead));
        assert!(!is_keyword_id(dead));
        assert_eq!(resolve_sym(dead), "reclaim-no-tls-cache");
        assert_eq!(
            resolve_sym_lisp_string(dead).as_bytes(),
            b"reclaim-no-tls-cache"
        );
        symbol_name_id(dead)
    })
    .join()
    .expect("peer thread read");

    let reg_epoch_before = symbol_registry_epoch_value();
    let mat_epoch_before = SYMBOL_NAME_MATERIALIZATION_EPOCH.load(Ordering::Acquire);

    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 1);
    assert!(is_free(dead));

    assert_eq!(
        symbol_registry_epoch_value(),
        reg_epoch_before,
        "releasing a collectable symbol must not bump symbol_registry_epoch or wipe canonical TLS caches"
    );
    assert_eq!(
        SYMBOL_NAME_MATERIALIZATION_EPOCH.load(Ordering::Acquire),
        mat_epoch_before,
        "releasing a collectable symbol must not bump SYMBOL_NAME_MATERIALIZATION_EPOCH"
    );

    // Reuse `dead` for a canonical keyword and verify both threads immediately
    // observe the new canonical keyword without any epoch bump.
    let kw_name = format!(":reclaim-reused-kw-{}", dead.0);
    let reborn = {
        let mut registry = global_symbol_registry().write();
        let free = &mut registry.collectable.free_ids;
        let pos = free.iter().position(|&id| id == dead).expect("still free");
        let last = free.len() - 1;
        free.swap(pos, last);
        registry.intern(&kw_name)
    };
    assert_eq!(reborn, dead, "reused the released SymId");
    assert!(is_canonical_id(reborn));
    assert!(is_keyword_id(reborn));
    assert_ne!(symbol_name_id(reborn), peer_saw_old);
    assert_eq!(resolve_sym(reborn), kw_name);
    assert_eq!(
        resolve_lisp_visible_symbol_name(reborn).text().as_bytes(),
        kw_name.as_bytes()
    );

    let kw_name_peer = kw_name.clone();
    std::thread::spawn(move || {
        assert!(is_canonical_id(reborn));
        assert!(is_keyword_id(reborn));
        assert_eq!(resolve_sym(reborn), kw_name_peer);
    })
    .join()
    .expect("peer thread after reuse");
}

#[test]
fn contended_condemn_preserves_heap_only_symbol_name_across_sweep() {
    use std::sync::{Arc, Barrier};

    let mut heap = TestHeap::new();
    let name = TaggedValue::string("blocker1-contended-heap-only-name");
    let sym = make_collectable_uninterned_symbol_with_name_value(name);
    assert!(is_collectable_for_test(sym));

    // Hold a shared read guard on another thread across the full collection so
    // `condemn_unmarked_symbols`'s `try_write()` contends. The collector must
    // preserve the `HeapOnly` name string (never letting sweep free a `StringObj`
    // that remains live in `births`/`name_values`) and must not deadlock.
    let acquired = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let acquired_bg = Arc::clone(&acquired);
    let release_bg = Arc::clone(&release);
    let reader = std::thread::spawn(move || {
        let _guard = global_symbol_registry().read();
        acquired_bg.wait();
        release_bg.wait();
    });
    acquired.wait();

    heap.collect_rooted(std::iter::empty());

    release.wait();
    reader.join().expect("reader thread");

    // `sym` could not be condemned while contended, so it is still live and its
    // `HeapOnly` name string MUST still be alive (not swept) and readable.
    assert!(is_collectable_for_test(sym));
    // Allocate fresh strings to churn any freed string slots before reading.
    for i in 0..64 {
        let _ = TaggedValue::string(&format!("churn-slot-{i}-xxxxxxxxxxxxxxxxxxxxxxxx"));
    }
    let vis = resolve_lisp_visible_symbol_name(sym);
    assert_eq!(vis.text().as_bytes(), b"blocker1-contended-heap-only-name");
    let dumped = global_symbol_registry().read().dump_symbol_table();
    let (names, symbol_names, _) = dumped.into_parts();
    assert_eq!(
        names[symbol_names[sym.0 as usize] as usize].as_bytes(),
        b"blocker1-contended-heap-only-name"
    );

    // On a subsequent uncontended cycle, `sym` is condemned and released cleanly.
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 1);
    assert!(is_free(sym));
}

#[test]
fn map_lisp_visible_symbol_names_handles_foreign_heap_only_symbol_without_panic() {
    let _heap = TestHeap::new();
    let sym = make_collectable_uninterned_symbol_with_name_value(TaggedValue::string(
        "foreign-batch-heap-only",
    ));
    let names = std::thread::spawn(move || {
        let _other_heap = TestHeap::new();
        map_lisp_visible_symbol_names(&[sym], |_, vis| vis.text().as_bytes().to_vec())
    })
    .join()
    .expect("peer heap batch resolve");
    assert_eq!(names, vec![b"foreign-batch-heap-only".to_vec()]);
}

#[test]
fn contended_condemn_sweeps_weak_hash_table_reached_only_through_rescued_gensym_cell() {
    use std::sync::{Arc, Barrier};

    let mut heap = TestHeap::new();
    let mut obarray = crate::symbol::Obarray::new();
    let sym = collectable("medium1-contended-weak-gensym");
    let dead_key = heap.alloc_cons(TaggedValue::fixnum(1), TaggedValue::fixnum(2));
    let weak_ht = heap.alloc_hash_table(crate::value::LispHashTable::new_with_options(
        crate::value::HashTableTest::Eq,
        8,
        Some(crate::value::HashTableWeakness::Key),
    ));
    crate::tagged::mutate::with_hash_table_mut(weak_ht, |ht| {
        ht.insert_value_unchecked(dead_key, TaggedValue::fixnum(99));
    })
    .expect("insert dead key into weak hash table");
    obarray.set_symbol_value_id(sym, weak_ht);

    // Hold a shared registry read lock on a peer thread across collection so
    // symbol condemnation contends and must rescue `sym`'s obarray cell.
    let acquired = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let acquired_bg = Arc::clone(&acquired);
    let release_bg = Arc::clone(&release);
    let reader = std::thread::spawn(move || {
        let _guard = global_symbol_registry().read();
        acquired_bg.wait();
        release_bg.wait();
    });
    acquired.wait();

    // Run a full STW collection with `obarray` armed and NO strong roots to
    // `sym`, `weak_ht`, or `dead_key`. Because condemnation contends, `sym`'s
    // cell (and thus `weak_ht`) is rescued — and `weak_ht` MUST be weak-swept
    // in the same cycle so `dead_key` is dropped rather than left dangling.
    heap.begin_stw_collection_for_test();
    heap.arm_collectable_symbol_cell_ephemerons(&obarray);
    heap.complete_collection_for_test();

    release.wait();
    reader.join().expect("reader thread");

    assert!(
        is_collectable_for_test(sym),
        "contended cycle must leave sym live"
    );
    let survived_ht = obarray
        .find_symbol_value(sym)
        .expect("rescued gensym value cell holds weak hash table");
    let count = survived_ht
        .as_hash_table()
        .expect("value is still a live hash table")
        .data
        .len();
    assert_eq!(
        count, 0,
        "weak hash table reached via contended gensym rescue must be weak-swept before object sweep"
    );
}

#[test]
fn arm_collectable_symbol_cell_ephemerons_preserves_multiple_mutator_obarrays() {
    let mut heap = TestHeap::new();
    let mut ob1 = crate::symbol::Obarray::new();
    let mut ob2 = crate::symbol::Obarray::new();
    let s1 = collectable("low2-multi-ob1");
    let s2 = collectable("low2-multi-ob2");
    let p1 = heap.alloc_cons(TaggedValue::fixnum(111), TaggedValue::fixnum(222));
    let p2 = heap.alloc_cons(TaggedValue::fixnum(333), TaggedValue::fixnum(444));
    ob1.set_symbol_value_id(s1, p1);
    ob2.set_symbol_value_id(s2, p2);

    heap.begin_stw_collection_for_test();
    heap.seed_root(TaggedValue::from_sym_id(s1));
    heap.seed_root(TaggedValue::from_sym_id(s2));
    heap.arm_collectable_symbol_cell_ephemerons(&ob1);
    heap.arm_collectable_symbol_cell_ephemerons(&ob2);
    heap.complete_collection_for_test();

    // Churn cons slots to overwrite any wrongly swept cons cell.
    for i in 0..256 {
        let _ = heap.alloc_cons(TaggedValue::fixnum(i), TaggedValue::fixnum(-i));
    }

    let got1 = ob1.find_symbol_value(s1).expect("s1 value");
    let got2 = ob2.find_symbol_value(s2).expect("s2 value");
    assert_eq!(got1.cons_car().as_fixnum(), Some(111));
    assert_eq!(got1.cons_cdr().as_fixnum(), Some(222));
    assert_eq!(got2.cons_car().as_fixnum(), Some(333));
    assert_eq!(got2.cons_cdr().as_fixnum(), Some(444));
}

#[test]
fn foreign_pin_mid_cycle_preserves_heap_only_symbol_name_across_sweep() {
    let mut heap = TestHeap::new();
    let heap_id = heap.tagged_heap_identity();
    let live_before = live_heap_only_symbol_count();
    let pending_before = pending_pinned_birth_scan_count();
    let name = TaggedValue::string("pin-mid-cycle-exact-name");
    let sym = make_collectable_uninterned_symbol_with_name_value(name);
    assert!(is_collectable_for_test(sym));
    assert_eq!(
        live_heap_only_symbol_count(),
        live_before + 1,
        "creating one HeapOnly symbol must increment LIVE_HEAP_ONLY_SYMBOLS by 1"
    );

    // 1. Start a full STW cycle on heap A and seed A's symbol-name roots
    //    (which deliberately omit unpinned `HeapOnly` names).
    heap.begin_stw_collection_for_test();
    let mut roots = Vec::new();
    collect_symbol_name_gc_roots(&mut roots, heap_id);
    for root in roots {
        heap.seed_root(root);
    }

    // 2. Simulate a foreign heap B calling `materialize_symbol_name_value`
    //    mid-cycle (after A seeded roots, before A runs `finish_stopped_mark_adapters`).
    global_symbol_registry()
        .write()
        .pin_if_foreign(sym, SymbolNameHeapId(heap_id + 1));
    assert!(!is_collectable_for_test(sym));
    assert_eq!(
        live_heap_only_symbol_count(),
        live_before + 1,
        "mid-cycle pin must keep LIVE_HEAP_ONLY_SYMBOLS elevated until birth-heap drain"
    );
    assert_eq!(
        pending_pinned_birth_scan_count(),
        pending_before + 1,
        "mid-cycle pin must increment PENDING_PINNED_BIRTH_SCANS until drain"
    );

    // 3. Complete collection (`mark_all` + `finish_stopped_mark_adapters` + sweep):
    //    `name` MUST have been marked and kept alive across sweep, and the
    //    pending birth entry must drain cleanly under the locked cycle.
    heap.complete_collection_for_test();
    assert_eq!(
        live_heap_only_symbol_count(),
        live_before,
        "locked cycle must drain pending HeapOnly pin from LIVE_HEAP_ONLY_SYMBOLS"
    );
    assert_eq!(
        pending_pinned_birth_scan_count(),
        pending_before,
        "locked cycle must drain pending pin from PENDING_PINNED_BIRTH_SCANS"
    );
    assert!(
        !global_symbol_registry()
            .read()
            .collectable
            .births
            .contains_key(&sym),
        "locked cycle must remove drained PinnedAwaitingBirthScan entry from births"
    );

    // Churn string slots to expose any UAF if `name` had been swept.
    for i in 0..64 {
        let _ = TaggedValue::string(&format!("churn-mid-pin-{i}-xxxxxxxxxxxxxxxxxxxx"));
    }
    let vis = resolve_lisp_visible_symbol_name(sym);
    assert_eq!(vis.text().as_bytes(), b"pin-mid-cycle-exact-name");

    // 4. Next full GC: `name` is now rooted in `name_value_roots`, ownership
    //    verification must report 0 problems, and the spelling survives.
    heap.begin_stw_collection_for_test();
    let mut next_roots = Vec::new();
    collect_symbol_name_gc_roots(&mut next_roots, heap_id);
    for root in next_roots {
        heap.seed_root(root);
    }
    heap.mark_all_for_test();
    assert_eq!(
        heap.verify_marked_objects_owned_for_test(),
        0,
        "post-mark ownership verifier must report 0 problems on follow-up GC"
    );
    heap.complete_collection_for_test();
    let vis_after = resolve_lisp_visible_symbol_name(sym);
    assert_eq!(vis_after.text().as_bytes(), b"pin-mid-cycle-exact-name");
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "re-entrant symbol registry read")]
fn reclaim_write_lock_tripwire_catches_same_thread_reentrant_read() {
    let _lock = SymbolReclaimLock::acquire_for_gc(true);
    let _ = symbol_birth_watermark();
}

#[test]
fn foreign_pin_mid_cycle_preserves_symbol_cell_value_across_sweep() {
    let mut heap = TestHeap::new();
    let heap_id = heap.tagged_heap_identity();
    let mut ob = crate::symbol::Obarray::new();
    let name = TaggedValue::string("pin-mid-cycle-cell-heap-only");
    let sym = make_collectable_uninterned_symbol_with_name_value(name);
    let cell_val = heap.alloc_cons(TaggedValue::fixnum(111), TaggedValue::fixnum(222));
    ob.set_symbol_value_id(sym, cell_val);
    assert!(is_collectable_for_test(sym));

    // 1. Start STW cycle on birth heap A, seed symbol-name roots, and arm the
    //    collectable cell ephemeron BEFORE the foreign pin occurs.
    heap.begin_stw_collection_for_test();
    let mut roots = Vec::new();
    collect_symbol_name_gc_roots(&mut roots, heap_id);
    for root in roots {
        heap.seed_root(root);
    }
    heap.arm_collectable_symbol_cell_ephemerons(&ob);

    // 2. Foreign heap B pins `sym` mid-cycle (after cell ephemeron arming,
    //    before `finish_stopped_mark_adapters`).
    global_symbol_registry()
        .write()
        .pin_if_foreign(sym, SymbolNameHeapId(heap_id + 1));
    assert!(!is_collectable_for_test(sym));

    // 3. Complete collection and churn cons slots to expose any UAF.
    heap.complete_collection_for_test();
    for i in 0..256 {
        let _ = heap.alloc_cons(TaggedValue::fixnum(-1), TaggedValue::fixnum(i));
    }
    let got = ob.find_symbol_value(sym).expect("pinned symbol cell value");
    assert_eq!(got.cons_car().as_fixnum(), Some(111));
    assert_eq!(got.cons_cdr().as_fixnum(), Some(222));

    // 4. Follow-up full GC: `sym` is now permanent so its cell is traced
    //    unconditionally and ownership verification must report 0 problems.
    heap.begin_stw_collection_for_test();
    let mut next_roots = Vec::new();
    collect_symbol_name_gc_roots(&mut next_roots, heap_id);
    for root in next_roots {
        heap.seed_root(root);
    }
    heap.arm_collectable_symbol_cell_ephemerons(&ob);
    heap.mark_all_for_test();
    assert_eq!(heap.verify_marked_objects_owned_for_test(), 0);
    heap.complete_collection_for_test();
    let got2 = ob.find_symbol_value(sym).expect("cell survives next GC");
    assert_eq!(got2.cons_car().as_fixnum(), Some(111));
    assert_eq!(got2.cons_cdr().as_fixnum(), Some(222));
}

#[test]
fn foreign_pin_mid_cycle_preserves_reader_atom_cell_value_across_sweep() {
    let mut heap = TestHeap::new();
    let heap_id = heap.tagged_heap_identity();
    let mut ob = crate::symbol::Obarray::new();
    let sym = global_symbol_registry().write().intern_reader_name(
        LispString::from_utf8("pin-mid-cycle-reader-atom"),
        ReaderSymbolKind::Uninterned(SymbolLifetime::Collectable),
    );
    assert_eq!(
        global_symbol_registry()
            .read()
            .slot(sym)
            .unwrap()
            .name_origin,
        SymbolNameOrigin::MultibyteAsciiAtom
    );
    // Also exercise a genuine `ReaderAtom` (unibyte vs multibyte non-ASCII
    // sharing the same identity atom) alongside `MultibyteAsciiAtom`.
    let raw_bytes = b"pin-mid-cycle-\xc3\xa9-reader-atom";
    let _ = global_symbol_registry().write().intern_reader_name(
        LispString::from_unibyte_slice(raw_bytes),
        ReaderSymbolKind::Canonical,
    );
    let declared_sym = global_symbol_registry().write().intern_reader_name(
        LispString::from_emacs_bytes_with_declared_chars(
            raw_bytes.to_vec(),
            crate::heap_types::GnuDeclaredCharacterCount::try_from(raw_bytes.len() as i128)
                .unwrap(),
        ),
        ReaderSymbolKind::Uninterned(SymbolLifetime::Collectable),
    );
    assert_eq!(
        global_symbol_registry()
            .read()
            .slot(declared_sym)
            .unwrap()
            .name_origin,
        SymbolNameOrigin::ReaderAtom
    );
    let cell_val = heap.alloc_cons(TaggedValue::fixnum(333), TaggedValue::fixnum(444));
    ob.set_symbol_value_id(sym, cell_val);
    assert!(is_collectable_for_test(sym));

    heap.begin_stw_collection_for_test();
    heap.arm_collectable_symbol_cell_ephemerons(&ob);

    // Foreign pin after ephemeron arming on a non-HeapOnly (`ReaderAtom`) symbol.
    global_symbol_registry()
        .write()
        .pin_if_foreign(sym, SymbolNameHeapId(heap_id + 1));
    assert!(!is_collectable_for_test(sym));

    heap.complete_collection_for_test();
    for i in 0..256 {
        let _ = heap.alloc_cons(TaggedValue::fixnum(-2), TaggedValue::fixnum(i));
    }
    let got = ob
        .find_symbol_value(sym)
        .expect("pinned reader-atom cell value");
    assert_eq!(got.cons_car().as_fixnum(), Some(333));
    assert_eq!(got.cons_cdr().as_fixnum(), Some(444));
}

#[test]
fn heap_drop_after_drained_pin_preserves_heap_only_symbol_name() {
    let sym = {
        let mut heap = TestHeap::new();
        let heap_id = heap.tagged_heap_identity();
        let name = TaggedValue::string("drained-pin-survives-heap-drop");
        let sym = make_collectable_uninterned_symbol_with_name_value(name);
        // Pin `sym`, then run one full GC so the pending birth entry drains
        // while `slot.name` is still `NO_NAME_ATOM`.
        pin_collectable_symbol(sym);
        assert!(!is_collectable_for_test(sym));
        heap.begin_stw_collection_for_test();
        let mut roots = Vec::new();
        collect_symbol_name_gc_roots(&mut roots, heap_id);
        for root in roots {
            heap.seed_root(root);
        }
        heap.complete_collection_for_test();
        // Dropping `heap` here calls `on_tagged_heap_drop(heap_id)`.
        sym
    };

    // Another heap reading `sym`'s visible name must still observe the exact
    // spelling (never tripping `missing exact Lisp string name value` or `""`).
    let _heap_b = TestHeap::new();
    let vis = resolve_lisp_visible_symbol_name(sym);
    assert_eq!(vis.text().as_bytes(), b"drained-pin-survives-heap-drop");
}
