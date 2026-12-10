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
    let condemned: Vec<SymId> =
        match condemn_unmarked_symbols(heap.tagged_heap_identity(), cycle_start, |_| false) {
            CondemnOutcome::Condemned(list) => list.into_iter().map(|(id, _)| id).collect(),
            CondemnOutcome::Contended => panic!("expected uncontended condemn"),
        };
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
    // again, is restored to Live + Permanent (so `slot(refused)` and
    // `resolve_sym(refused)` stay valid without panicking), and
    // `dump_symbol_table` does not dereference its swept name.
    let refused = collectable("reclaim-test-refused-cell");
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|id| id != refused), 0);
    assert!(!is_free(refused));
    assert!(!is_collectable_for_test(refused));
    assert!(global_symbol_registry().read().slot(refused).is_some());
    let _ = resolve_sym(refused);
    let dumped = global_symbol_registry().read().dump_symbol_table();
    let (_, _, canonical) = dumped.into_parts();
    assert!(!canonical[refused.0 as usize]);
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 0);
}

#[test]
fn only_the_birth_heap_reclaims_and_a_foreign_name_read_pins() {
    let mut heap = TestHeap::new();
    let symbol = collectable("reclaim-test-foreign");
    let other = heap.tagged_heap_identity() + 1;
    assert!(matches!(
        condemn_unmarked_symbols(other, symbol_birth_watermark(), |_| false),
        CondemnOutcome::Condemned(ref list) if list.is_empty()
    ));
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
