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
    assert!(rooted(name_word), "make-symbol roots its name object");

    heap.collect_rooted(std::iter::empty());
    assert!(!is_collectable_for_test(dead), "the cycle condemned it");
    assert_eq!(heap.release_unreached_symbols(|_| true), 1);
    assert_eq!(heap.released_symbol_count(), 1);
    assert!(is_free(dead), "the slot is released onto the free list");
    assert!(
        !rooted(name_word),
        "the dead symbol's name is no longer a root"
    );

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
    let condemned = condemn_unmarked_symbols(heap.tagged_heap_identity(), cycle_start, |_| false);
    assert!(!condemned.contains(&late));
    assert!(is_collectable_for_test(late));
    // Nothing references what the direct call condemned; free it.
    release_unreached_symbols(heap.tagged_heap_identity(), &condemned);
}

#[test]
fn a_symbol_whose_cell_the_world_keeps_stays_allocated_and_is_not_condemned_again() {
    let mut heap = TestHeap::new();
    let kept = collectable("reclaim-test-kept-cell");
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|id| id != kept), 0);
    assert_eq!(resolve_sym(kept), "reclaim-test-kept-cell");
    assert!(
        !is_collectable_for_test(kept),
        "a refused symbol is permanent"
    );
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 0);
}

#[test]
fn only_the_birth_heap_reclaims_and_a_foreign_name_read_pins() {
    let mut heap = TestHeap::new();
    let symbol = collectable("reclaim-test-foreign");
    let other = heap.tagged_heap_identity() + 1;
    assert!(condemn_unmarked_symbols(other, symbol_birth_watermark(), |_| false).is_empty());
    global_symbol_registry()
        .write()
        .collectable
        .pin_if_foreign(symbol, SymbolNameHeapId(other));
    assert!(!is_collectable_for_test(symbol));
    heap.collect_rooted(std::iter::empty());
    assert_eq!(heap.release_unreached_symbols(|_| true), 0);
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
