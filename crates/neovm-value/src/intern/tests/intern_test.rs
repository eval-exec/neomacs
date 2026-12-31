use super::*;
use crate::intern::b13_test_hooks::resolve_sym_name_value;

fn unibyte_name(bytes: &[u8]) -> crate::heap_types::LispString {
    crate::heap_types::LispString::from_unibyte(bytes.to_vec())
}

#[test]
fn name_interner_dedup() {
    crate::test_utils::init_test_tracing();
    let mut interner = StringInterner::new();
    let a = interner.intern("foo");
    let b = interner.intern("foo");
    let c = interner.intern("bar");
    assert_eq!(a, b);
    assert_ne!(a, c);
    assert_eq!(interner.resolve(a), "foo");
    assert_eq!(interner.resolve(c), "bar");
}

#[test]
fn ordinary_symbol_slot_stays_compact() {
    assert!(
        std::mem::size_of::<SymbolSlot>() <= 2 * std::mem::size_of::<u32>(),
        "ordinary symbols must not pay for rare per-symbol metadata"
    );
}

#[test]
fn dense_thread_symbol_cache_stays_within_two_words() {
    assert!(
        std::mem::size_of::<SymbolCacheEntry>() <= 2 * std::mem::size_of::<usize>(),
        "dense symbol cache entries must remain at most two machine words"
    );
}

#[test]
fn dense_name_to_symbol_cache_uses_raw_u32_slots() {
    assert_eq!(std::mem::size_of::<u32>(), 4);
    assert_eq!(std::mem::size_of::<Option<SymId>>(), 8);
}

#[test]
fn immutable_symbol_name_resolution_reads_the_registry_once_per_thread() {
    crate::test_utils::init_test_tracing();
    let symbol = intern("immutable-name-cache-registry-read-probe");

    reset_resolve_sym_lisp_string_registry_reads();
    for _ in 0..64 {
        std::hint::black_box(resolve_sym_lisp_string(symbol));
    }

    assert_eq!(resolve_sym_lisp_string_registry_reads(), 1);
}

#[test]
fn atom_only_symbol_names_are_cached_and_rooted_per_heap_identity() {
    crate::test_utils::init_test_tracing();
    let symbol = intern("atom-only-symbol-name-per-heap-probe");

    let mut first_heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut first_heap);
    let first_heap_id = crate::tagged::gc::current_tagged_heap_identity().unwrap();
    let first = materialize_symbol_name_value(symbol);
    assert_eq!(materialize_symbol_name_value(symbol).bits(), first.bits());

    let mut second_heap = crate::tagged::gc::TaggedHeap::new();
    // SAFETY: bare `TaggedHeap` unit test switching heaps on this thread.
    unsafe { crate::tagged::gc::clear_tagged_heap_if_installed(&first_heap) };
    crate::tagged::gc::set_tagged_heap(&mut second_heap);
    let second_heap_id = crate::tagged::gc::current_tagged_heap_identity().unwrap();
    let second = materialize_symbol_name_value(symbol);
    assert_ne!(
        first.bits(),
        second.bits(),
        "heap-local Lisp objects must never cross evaluator heaps"
    );

    // SAFETY: bare `TaggedHeap` unit test switching heaps on this thread.
    unsafe { crate::tagged::gc::clear_tagged_heap_if_installed(&second_heap) };
    crate::tagged::gc::set_tagged_heap(&mut first_heap);
    assert_eq!(materialize_symbol_name_value(symbol).bits(), first.bits());
    let mut first_roots = Vec::new();
    collect_symbol_name_gc_roots(&mut first_roots, first_heap_id);
    assert!(first_roots.iter().any(|root| root.bits() == first.bits()));

    // SAFETY: bare `TaggedHeap` unit test switching heaps on this thread.
    unsafe { crate::tagged::gc::clear_tagged_heap_if_installed(&first_heap) };
    crate::tagged::gc::set_tagged_heap(&mut second_heap);
    let mut second_roots = Vec::new();
    collect_symbol_name_gc_roots(&mut second_roots, second_heap_id);
    assert!(second_roots.iter().any(|root| root.bits() == second.bits()));
    assert!(!second_roots.iter().any(|root| root.bits() == first.bits()));
}

#[test]
fn atom_only_symbol_name_resolution_skips_the_rare_exact_object_table() {
    crate::test_utils::init_test_tracing();
    let mut heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut heap);
    let symbol = intern("atom-only-symbol-name-storage-probe");

    reset_symbol_name_value_probes();
    let materialized = materialize_symbol_name_value(symbol);
    assert!(materialized.is_string());
    let (exact_probes, materialized_probes) = symbol_name_value_probes();

    assert_eq!(
        exact_probes, 0,
        "an atom-backed symbol must not probe the table reserved for Lisp-supplied name objects"
    );
    assert!(
        materialized_probes >= 1,
        "atom-backed lookup must use the per-heap materialized-name table"
    );
}

#[test]
fn visible_symbol_name_reads_follow_materialization_mutation_and_gc() {
    let mut heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut heap);
    let heap_id = crate::tagged::gc::current_tagged_heap_identity().unwrap();
    let symbol = intern("visible-name-materialization-probe");
    for _ in 0..3 {
        assert!(matches!(
            resolve_lisp_visible_symbol_name(symbol),
            LispVisibleSymbolName::Atom { .. }
        ));
    }

    let name = materialize_symbol_name_value(symbol);
    for replacement in ['X', 'Y'] {
        assert!(matches!(
            resolve_lisp_visible_symbol_name(symbol),
            LispVisibleSymbolName::LispObject(value) if value.bits() == name.bits()
        ));
        // Same-char-count byte write: the value-layer primitive behind the
        // former builtin_aset setup; the assertions above/below are unchanged.
        name.set_string_byte_same_char_count(0, replacement as u8);
        let mut roots = Vec::new();
        collect_symbol_name_gc_roots(&mut roots, heap_id);
        heap.collect_rooted(roots.into_iter());
        assert_eq!(
            resolve_lisp_visible_symbol_name(symbol).text().as_bytes()[0],
            replacement as u8
        );
    }
}

#[test]
fn visible_symbol_name_reads_reuse_registry_lookup_until_materialization() {
    let mut heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut heap);
    let symbol = intern("visible-name-registry-read-probe");
    reset_symbol_name_value_probes();
    for _ in 0..64 {
        std::hint::black_box(resolve_lisp_visible_symbol_name(symbol));
    }
    assert_eq!(symbol_name_value_probes(), (0, 1));

    let name = materialize_symbol_name_value(symbol);
    reset_symbol_name_value_probes();
    for _ in 0..64 {
        assert!(matches!(
            resolve_lisp_visible_symbol_name(symbol),
            LispVisibleSymbolName::LispObject(value) if value.bits() == name.bits()
        ));
    }
    assert_eq!(symbol_name_value_probes(), (0, 1));

    let exact_name = TaggedValue::string("visible-name-exact-registry-read-probe");
    let exact_symbol = make_uninterned_symbol_with_name_value(exact_name);
    reset_symbol_name_value_probes();
    for _ in 0..64 {
        assert!(matches!(
            resolve_lisp_visible_symbol_name(exact_symbol),
            LispVisibleSymbolName::LispObject(value) if value.bits() == exact_name.bits()
        ));
    }
    assert_eq!(symbol_name_value_probes(), (1, 0));
}

#[test]
fn visible_symbol_name_reads_reuse_a_large_working_set() {
    let mut heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut heap);
    let symbols: Vec<_> = (0..1024)
        .map(|i| {
            let spelling = format!("visible-name-replacement-{i}");
            let symbol = make_uninterned_symbol(&spelling);
            if i % 2 == 0 {
                materialize_symbol_name_value(symbol);
            }
            (symbol, spelling)
        })
        .collect();
    for pass in 0..2 {
        reset_symbol_name_value_probes();
        for (symbol, spelling) in &symbols {
            assert_eq!(
                resolve_lisp_visible_symbol_name(*symbol)
                    .text()
                    .as_utf8_str(),
                Some(spelling.as_str())
            );
        }
        if pass == 1 {
            assert_eq!(
                symbol_name_value_probes(),
                (0, 0),
                "a warmed scan must not thrash a fixed number of cache slots"
            );
        }
    }
}

#[test]
fn visible_symbol_name_reads_follow_heap_switch_and_drop() {
    let mut first_heap = Box::new(crate::tagged::gc::TaggedHeap::new());
    crate::tagged::gc::set_tagged_heap(&mut first_heap);
    let name = TaggedValue::string("visible-name-heap-switch-probe");
    let symbol = make_uninterned_symbol_with_name_value(name);
    assert!(matches!(
        resolve_lisp_visible_symbol_name(symbol),
        LispVisibleSymbolName::LispObject(value) if value.bits() == name.bits()
    ));

    let mut second_heap = crate::tagged::gc::TaggedHeap::new();
    // SAFETY: bare `TaggedHeap` unit test switching heaps on this thread.
    unsafe { crate::tagged::gc::clear_tagged_heap_if_installed(&first_heap) };
    crate::tagged::gc::set_tagged_heap(&mut second_heap);
    assert!(matches!(
        resolve_lisp_visible_symbol_name(symbol),
        LispVisibleSymbolName::Atom { .. }
    ));
    let second_name = materialize_symbol_name_value(symbol);
    assert_ne!(second_name.bits(), name.bits());
    assert!(matches!(
        resolve_lisp_visible_symbol_name(symbol),
        LispVisibleSymbolName::LispObject(value) if value.bits() == second_name.bits()
    ));

    // SAFETY: bare `TaggedHeap` unit test switching heaps on this thread.
    unsafe { crate::tagged::gc::clear_tagged_heap_if_installed(&second_heap) };
    crate::tagged::gc::set_tagged_heap(&mut first_heap);
    assert!(matches!(
        resolve_lisp_visible_symbol_name(symbol),
        LispVisibleSymbolName::LispObject(value) if value.bits() == name.bits()
    ));
    drop(first_heap);
    assert!(crate::tagged::gc::current_tagged_heap_identity().is_none());
    assert!(matches!(
        resolve_lisp_visible_symbol_name(symbol),
        LispVisibleSymbolName::Atom { .. }
    ));
    crate::tagged::gc::set_tagged_heap(&mut second_heap);
    assert!(matches!(
        resolve_lisp_visible_symbol_name(symbol),
        LispVisibleSymbolName::LispObject(value) if value.bits() == second_name.bits()
    ));
}

#[test]
fn visible_symbol_name_reads_survive_thread_cache_destruction() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    struct ReadNameOnDrop {
        symbol: SymId,
        checked: Arc<AtomicBool>,
    }
    impl Drop for ReadNameOnDrop {
        fn drop(&mut self) {
            assert_eq!(
                resolve_lisp_visible_symbol_name(self.symbol)
                    .text()
                    .as_utf8_str(),
                Some("visible-name-thread-exit-probe")
            );
            self.checked.store(true, Ordering::Relaxed);
        }
    }
    thread_local! {
        static READ_ON_DROP: RefCell<Option<ReadNameOnDrop>> = const { RefCell::new(None) };
    }

    let checked = Arc::new(AtomicBool::new(false));
    let on_thread = Arc::clone(&checked);
    std::thread::spawn(move || {
        let symbol = make_uninterned_symbol("visible-name-thread-exit-probe");
        // TLS destructors run in reverse initialization order. Register the
        // diagnostic first so its read runs after the name cache is destroyed.
        READ_ON_DROP.with(|slot| {
            *slot.borrow_mut() = Some(ReadNameOnDrop {
                symbol,
                checked: on_thread,
            });
        });
        std::hint::black_box(resolve_lisp_visible_symbol_name(symbol));
    })
    .join()
    .unwrap();
    assert!(checked.load(Ordering::Relaxed));
}

#[test]
fn visible_symbol_name_reads_preserve_identity_after_unintern_and_restore() {
    let mut heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut heap);
    let spelling = "visible-name-unintern-restore-probe";
    let name = TaggedValue::string(spelling);
    let symbol = intern_lisp_value(name);
    for _ in 0..3 {
        assert!(matches!(
            resolve_lisp_visible_symbol_name(symbol),
            LispVisibleSymbolName::LispObject(value) if value.bits() == name.bits()
        ));
    }
    assert!(unintern_canonical_id(symbol));
    let replacement = intern(spelling);
    assert_ne!(symbol, replacement);
    let restored =
        restore_runtime_interner(&[unibyte_name(spelling.as_bytes())], &[0], Some(&[true]))
            .unwrap();
    assert_eq!(restored.symbols, vec![replacement]);
    assert!(matches!(
        resolve_lisp_visible_symbol_name(symbol),
        LispVisibleSymbolName::LispObject(value) if value.bits() == name.bits()
    ));
    assert!(matches!(
        resolve_lisp_visible_symbol_name(replacement),
        LispVisibleSymbolName::Atom { .. }
    ));
}

#[test]
fn lisp_object_symbol_name_resolution_uses_its_declared_storage_first() {
    crate::test_utils::init_test_tracing();
    let mut heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut heap);
    let name = crate::value::Value::string("lisp-object-symbol-name-storage-probe");
    let symbol = make_uninterned_symbol_with_name_value(name);

    reset_symbol_name_value_probes();
    assert_eq!(resolve_sym_name_value(symbol).unwrap().bits(), name.bits());
    assert_eq!(
        symbol_name_value_probes(),
        (1, 0),
        "a Lisp-created symbol should find its exact name object without probing the materialized fallback"
    );
}

#[test]
fn name_to_symbol_cache_round_trips_nonzero_ids() {
    let name_id = NameId(7);
    let sym_id = SymId(11);
    thread_local_record_canonical_symbol_for_name(name_id, sym_id);
    assert_eq!(
        thread_local_canonical_symbol_for_name(name_id),
        Some(sym_id)
    );

    thread_local_record_canonical_symbol_for_name(name_id, NIL_SYM_ID);
    assert_eq!(thread_local_canonical_symbol_for_name(name_id), None);
}

#[test]
fn runtime_intern() {
    crate::test_utils::init_test_tracing();
    let a = intern("hello");
    let b = intern("hello");
    let c = intern("world");
    assert_eq!(a, b);
    assert_ne!(a, c);
    assert_eq!(resolve_sym(a), "hello");
    assert_eq!(resolve_sym(c), "world");
}

#[test]
fn runtime_intern_cache_borrows_canonical_name_storage() {
    crate::test_utils::init_test_tracing();
    let input = String::from("runtime-intern-cache-borrowed-name");
    let id = intern(&input);
    let canonical_name = resolve_sym(id);

    INTERN_STR_CACHE.with(|cache| {
        let cache = cache.borrow();
        let (cached_name, cached_id) = cache
            .get_key_value(input.as_str())
            .expect("intern should populate the thread-local string cache");
        assert_eq!(*cached_id, id);
        assert_eq!(cached_name.as_ptr(), canonical_name.as_ptr());
    });
}

#[test]
fn runtime_symbol_name_id_stable_across_growth() {
    crate::test_utils::init_test_tracing();
    let early = intern("early-runtime-name");
    let early_name = symbol_name_id(early);
    for i in 0..500 {
        intern(&format!("growth-runtime-{i}"));
    }
    assert_eq!(symbol_name_id(early), early_name);
    assert_eq!(resolve_name(early_name), "early-runtime-name");
}

#[test]
fn name_interner_empty_string() {
    crate::test_utils::init_test_tracing();
    let mut interner = StringInterner::new();
    let id = interner.intern("");
    assert_eq!(interner.resolve(id), "");
    assert_eq!(interner.intern(""), id);
}

#[test]
fn name_interner_many_strings() {
    crate::test_utils::init_test_tracing();
    let mut interner = StringInterner::new();
    let ids: Vec<NameId> = (0..1000)
        .map(|i| interner.intern(&format!("sym-{i}")))
        .collect();
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(interner.resolve(*id), format!("sym-{i}"));
    }
    let unique: std::collections::HashSet<NameId> = ids.iter().copied().collect();
    assert_eq!(unique.len(), 1000);
}

#[test]
fn name_interner_keeps_addresses_stable_across_chunk_growth() {
    crate::test_utils::init_test_tracing();
    let mut interner = StringInterner::new();
    let first = interner.intern("first-chunked-name");
    let first_address = interner.resolve_lisp_string(first) as *const _;

    for i in 1..=NAME_ATOM_CHUNK {
        interner.intern(&format!("chunked-name-{i}"));
    }

    assert_eq!(
        interner.resolve_lisp_string(first) as *const _,
        first_address
    );
    assert_eq!(interner.resolve(first), "first-chunked-name");
    assert_eq!(
        interner.resolve(NameId(NAME_ATOM_CHUNK as u32)),
        format!("chunked-name-{NAME_ATOM_CHUNK}")
    );
}

#[test]
fn name_interner_idempotent() {
    crate::test_utils::init_test_tracing();
    let mut interner = StringInterner::new();
    let first = interner.intern("repeated");
    for _ in 0..100 {
        assert_eq!(interner.intern("repeated"), first);
    }
}

#[test]
fn name_interner_canonicalizes_ascii_multibyte_names_to_unibyte_atoms() {
    crate::test_utils::init_test_tracing();
    let mut interner = StringInterner::new();
    let multibyte = crate::heap_types::LispString::from_utf8("batch-byte-compile");
    let unibyte = crate::heap_types::LispString::from_unibyte(b"batch-byte-compile".to_vec());

    let from_multibyte = interner.intern_lisp_string(&multibyte);
    let from_unibyte = interner.intern_lisp_string(&unibyte);

    assert_eq!(from_multibyte, from_unibyte);
    let resolved = interner.resolve_lisp_string(from_multibyte);
    assert_eq!(resolved.as_bytes(), b"batch-byte-compile");
    assert!(!resolved.is_multibyte());
}

#[test]
fn name_interner_lookup_reuses_ascii_multibyte_canonical_atom() {
    crate::test_utils::init_test_tracing();
    let mut interner = StringInterner::new();
    let multibyte = crate::heap_types::LispString::from_utf8("symbol-name");

    let id = interner.intern_lisp_string(&multibyte);

    assert_eq!(interner.lookup("symbol-name"), Some(id));
    assert_eq!(interner.intern("symbol-name"), id);
}

#[test]
fn name_interner_borrowed_lookup_preserves_non_ascii_representation() {
    crate::test_utils::init_test_tracing();
    let mut interner = StringInterner::new();
    let text = "lambda-λ";
    let multibyte = crate::heap_types::LispString::from_utf8(text);
    let unibyte = crate::heap_types::LispString::from_unibyte(text.as_bytes().to_vec());

    let from_str = interner.intern(text);
    assert_eq!(interner.lookup(text), Some(from_str));
    assert_eq!(interner.intern_lisp_string(&multibyte), from_str);

    let from_unibyte = interner.intern_lisp_string(&unibyte);
    assert_ne!(from_unibyte, from_str);
    assert_eq!(interner.lookup_lisp_string(&unibyte), Some(from_unibyte));
}

#[test]
fn symid_copy_eq_hash() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let a = registry.intern("x");
    let b = a;
    assert_eq!(a, b);

    use std::collections::HashSet;
    let mut set = HashSet::new();
    set.insert(a);
    assert!(set.contains(&b));
}

#[test]
fn resolve_sym_stable_across_growth() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let early = registry.intern("early");
    assert_eq!(registry.resolve(early), "early");
    for i in 0..500 {
        registry.intern(&format!("growth-{i}"));
    }
    assert_eq!(registry.resolve(early), "early");
}

#[test]
fn canonical_id_distinguishes_interned_from_uninterned_duplicates() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let canonical = registry.intern("dup");
    let uninterned = registry.make_uninterned_symbol("dup");

    assert!(registry.is_canonical_id(canonical));
    assert!(!registry.is_canonical_id(uninterned));
    assert_eq!(registry.lookup("dup"), Some(canonical));
}

#[test]
fn runtime_registry_canonicalizes_ascii_multibyte_and_unibyte_names() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let multibyte = crate::heap_types::LispString::from_utf8("foo");
    let unibyte = crate::heap_types::LispString::from_unibyte(b"foo".to_vec());

    let from_multibyte = registry.intern_lisp_string(&multibyte);
    let from_unibyte = registry.intern_lisp_string(&unibyte);

    assert_eq!(from_multibyte, from_unibyte);
    let resolved = registry.resolve_lisp_string(from_multibyte);
    assert_eq!(resolved.as_bytes(), b"foo");
    assert!(!resolved.is_multibyte());
}

#[test]
fn canonical_id_survives_dump_style_reconstruction() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let remap = registry
        .restore_dump_symbol_table(
            &[
                unibyte_name(b"nil"),
                unibyte_name(b"t"),
                unibyte_name(b"dup"),
            ],
            &[0, 1, 2, 2],
            None,
        )
        .expect("dump symbol table should restore");

    assert!(registry.is_canonical_id(remap.symbols[2]));
    assert!(!registry.is_canonical_id(remap.symbols[3]));
    assert_eq!(registry.lookup("dup"), Some(remap.symbols[2]));
}

#[test]
fn restore_dump_publishes_all_slots_in_one_section() {
    crate::test_utils::init_test_tracing();
    // Hold the global registry write guard across the snapshot and the
    // restore: every global publication section needs this guard, so the
    // section-count delta is deterministic while test-local registries use
    // `CanonicalPublication::Local` (unarmed, uncounted).
    let mut registry = global_symbol_registry().write();
    let before = super::canonical_index::publication_sections_opened_for_test();
    let remap = registry
        .restore_dump_symbol_table(
            &[
                unibyte_name(b"gc-one-section-restore-a"),
                unibyte_name(b"gc-one-section-restore-b"),
            ],
            &[0, 1],
            Some(&[true, false]),
        )
        .expect("dump symbol table should restore");
    let sections = super::canonical_index::publication_sections_opened_for_test() - before;
    assert_eq!(
        sections, 1,
        "the dump restore must publish its whole batch in one section"
    );
    assert_eq!(remap.symbols.len(), 2);
    assert_eq!(
        super::canonical_index::published(remap.symbols[0]),
        Some(true),
        "a canonical restored slot is published true"
    );
    assert_eq!(
        super::canonical_index::published(remap.symbols[1]),
        Some(false),
        "an uninterned restored slot is published false, not left unpublished"
    );
}

#[test]
fn restore_dump_slots_remaps_reordered_layout() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let runtime_bar = registry.intern("bar");
    let runtime_foo = registry.intern("foo");

    let remap = registry
        .restore_dump_symbol_table(
            &[
                unibyte_name(b"nil"),
                unibyte_name(b"t"),
                unibyte_name(b"bar"),
                unibyte_name(b"foo"),
            ],
            &[0, 1, 3, 2],
            Some(&[true, true, true, true]),
        )
        .expect("dump symbol table should restore");

    assert_eq!(
        remap.symbols,
        vec![NIL_SYM_ID, T_SYM_ID, runtime_foo, runtime_bar]
    );
}

#[test]
fn restore_dump_slots_preserves_lone_uninterned_slot() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let remap = registry
        .restore_dump_symbol_table(
            &[
                unibyte_name(b"nil"),
                unibyte_name(b"t"),
                unibyte_name(b"solo"),
            ],
            &[0, 1, 2],
            Some(&[true, true, false]),
        )
        .expect("dump symbol table should restore");

    assert_eq!(registry.resolve(remap.symbols[2]), "solo");
    assert!(!registry.is_canonical_id(remap.symbols[2]));
    assert_eq!(registry.lookup("solo"), None);
}

#[test]
fn dump_symbol_table_separates_name_atoms_from_symbol_slots() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let canonical = registry.intern("shared-name");
    let uninterned = registry.make_uninterned_symbol("shared-name");

    let dumped = registry.dump_symbol_table();

    let shared_name_id = registry.name_id(canonical);
    assert_eq!(registry.name_id(uninterned), shared_name_id);
    assert_eq!(
        dumped.names[shared_name_id.0 as usize],
        unibyte_name(b"shared-name")
    );
    assert_eq!(dumped.symbol_names[canonical.0 as usize], shared_name_id.0);
    assert_eq!(dumped.symbol_names[uninterned.0 as usize], shared_name_id.0);
    assert!(dumped.canonical[canonical.0 as usize]);
    assert!(!dumped.canonical[uninterned.0 as usize]);
}

#[test]
fn restore_dump_symbol_table_reuses_existing_name_atoms() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let existing = registry.intern("shared-name");
    let existing_name = registry.name_id(existing);

    let remap = registry
        .restore_dump_symbol_table(
            &[
                unibyte_name(b"nil"),
                unibyte_name(b"t"),
                unibyte_name(b"shared-name"),
            ],
            &[0, 1, 2, 2],
            Some(&[true, true, true, false]),
        )
        .expect("dump symbol table should restore");

    assert_eq!(registry.name_id(remap.symbols[2]), existing_name);
    assert_eq!(registry.name_id(remap.symbols[3]), existing_name);
    assert!(registry.is_canonical_id(remap.symbols[2]));
    assert!(!registry.is_canonical_id(remap.symbols[3]));
}

#[test]
fn restore_dump_symbol_table_supports_multiple_independent_layouts() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();

    let first = registry
        .restore_dump_symbol_table(
            &[
                unibyte_name(b"nil"),
                unibyte_name(b"t"),
                unibyte_name(b"foo"),
                unibyte_name(b"bar"),
            ],
            &[0, 1, 2, 3],
            Some(&[true, true, true, true]),
        )
        .expect("first dump symbol table should restore");

    let second = registry
        .restore_dump_symbol_table(
            &[
                unibyte_name(b"nil"),
                unibyte_name(b"t"),
                unibyte_name(b"bar"),
                unibyte_name(b"foo"),
            ],
            &[0, 1, 2, 3],
            Some(&[true, true, true, true]),
        )
        .expect("second dump symbol table should restore");

    assert_eq!(registry.resolve(first.symbols[2]), "foo");
    assert_eq!(registry.resolve(first.symbols[3]), "bar");
    assert_eq!(registry.resolve(second.symbols[2]), "bar");
    assert_eq!(registry.resolve(second.symbols[3]), "foo");
    assert_eq!(first.symbols[2], second.symbols[3]);
    assert_eq!(first.symbols[3], second.symbols[2]);
}

#[test]
fn restore_dump_symbol_table_rejects_duplicate_canonical_names() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();

    let err = registry
        .restore_dump_symbol_table(
            &[
                unibyte_name(b"nil"),
                unibyte_name(b"t"),
                unibyte_name(b"dup"),
            ],
            &[0, 1, 2, 2],
            Some(&[true, true, true, true]),
        )
        .expect_err("duplicate canonical names should be rejected");

    assert!(
        err.contains("canonical symbol slots"),
        "unexpected error: {err}"
    );
    assert!(err.contains("dup"), "unexpected error: {err}");
}

#[test]
fn symbol_registry_exposes_name_ids_separately() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let canonical = registry.intern("shared-name");
    let uninterned = registry.make_uninterned_symbol("shared-name");

    let canonical_name = registry.name_id(canonical);
    let uninterned_name = registry.name_id(uninterned);

    assert_eq!(canonical_name, uninterned_name);
    assert_eq!(registry.resolve_name(canonical_name), "shared-name");
    assert_ne!(canonical, uninterned);
}

#[test]
fn uninterned_symbol_name_value_roots_are_heap_owned() {
    crate::test_utils::init_test_tracing();

    let mut heap1 = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut heap1);
    let heap1_id = crate::tagged::gc::current_tagged_heap_identity().unwrap();
    let name = crate::value::Value::string("owned-symbol-name");
    let sym = make_uninterned_symbol_with_name_value(name);

    assert_eq!(resolve_sym_name_value(sym), Some(name));
    let mut roots = Vec::new();
    collect_symbol_name_gc_roots(&mut roots, heap1_id);
    assert!(roots.contains(&name));

    let mut heap2 = crate::tagged::gc::TaggedHeap::new();
    // SAFETY: bare `TaggedHeap` unit test switching heaps on this thread.
    unsafe { crate::tagged::gc::clear_tagged_heap_if_installed(&heap1) };
    crate::tagged::gc::set_tagged_heap(&mut heap2);
    let heap2_id = crate::tagged::gc::current_tagged_heap_identity().unwrap();
    let mut roots = Vec::new();
    collect_symbol_name_gc_roots(&mut roots, heap2_id);

    assert!(!roots.contains(&name));
    assert_eq!(resolve_sym_name_value(sym), None);
    assert_eq!(
        resolve_sym_lisp_string(sym).as_utf8_str(),
        Some("owned-symbol-name")
    );
}

#[test]
fn shared_symbol_name_object_is_one_gc_root_per_heap() {
    crate::test_utils::init_test_tracing();

    let mut heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut heap);
    let heap_id = crate::tagged::gc::current_tagged_heap_identity().unwrap();
    let name = crate::value::Value::string("shared-symbol-name-root");

    let first = make_uninterned_symbol_with_name_value(name);
    let second = make_uninterned_symbol_with_name_value(name);
    assert_ne!(first, second, "make-symbol identity must remain unique");
    assert_eq!(resolve_sym_name_value(first), Some(name));
    assert_eq!(resolve_sym_name_value(second), Some(name));

    let equal_but_distinct_name = crate::value::Value::string("shared-symbol-name-root");
    assert_ne!(
        equal_but_distinct_name.bits(),
        name.bits(),
        "the regression fixture needs two equal strings with distinct identities"
    );
    let third = make_uninterned_symbol_with_name_value(equal_but_distinct_name);
    assert_eq!(resolve_sym_name_value(third), Some(equal_but_distinct_name));

    let mut roots = Vec::new();
    collect_symbol_name_gc_roots(&mut roots, heap_id);
    let shared_occurrences = roots
        .iter()
        .filter(|root| root.bits() == name.bits())
        .count();
    assert_eq!(
        shared_occurrences, 1,
        "one shared Lisp name object should occupy one GC root slot"
    );
    let distinct_occurrences = roots
        .iter()
        .filter(|root| root.bits() == equal_but_distinct_name.bits())
        .count();
    assert_eq!(
        distinct_occurrences, 1,
        "equal-but-distinct name objects must retain separate GC roots"
    );
}

#[test]
fn sym_id_debug_resolves_the_symbol_name() {
    crate::test_utils::init_test_tracing();
    // `Debug` must name the symbol (readable bug reports), not print a bare id.
    let id = intern("peculiar-debug-probe-symbol");
    let rendered = format!("{id:?}");
    assert!(
        rendered.starts_with("SymId(") && rendered.contains("peculiar-debug-probe-symbol"),
        "SymId Debug should include the resolved name, got {rendered}"
    );
    // A struct embedding SymId (e.g. a signal) inherits the readable form.
    let embedded = format!("{:?}", (id, 7u8));
    assert!(
        embedded.contains("peculiar-debug-probe-symbol"),
        "got {embedded}"
    );
}

#[test]
fn sym_id_debug_handles_raw_unibyte_symbol_names() {
    crate::test_utils::init_test_tracing();
    let id = intern_lisp_string(&unibyte_name(&[0xff]));
    let rendered = format!("{id:?}");

    assert!(
        rendered == format!("SymId({})", id.0) || rendered == format!(r"SymId({} \xFF)", id.0),
        "got {rendered}"
    );
}

#[test]
fn symbol_diagnostics_preserve_unibyte_name_identity() {
    crate::test_utils::init_test_tracing();
    let raw_utf8_bytes = intern_lisp_string(&unibyte_name(&[0xc3, 0xa9]));
    let raw_high_byte = intern_lisp_string(&unibyte_name(&[0xff]));
    let unicode = intern_lisp_string(&crate::heap_types::LispString::from_utf8("é"));
    let literal_escape = intern(r"\303\251");
    let numeric = intern("377");

    assert_eq!(
        format_symbol_name_for_diagnostic(raw_utf8_bytes),
        r"\xC3\xA9"
    );
    assert_eq!(format_symbol_name_for_diagnostic(raw_high_byte), r"\xFF");
    assert_eq!(format_symbol_name_for_diagnostic(unicode), "é");
    assert_eq!(
        format_symbol_name_for_diagnostic(literal_escape),
        r"\\303\\251"
    );
    assert_eq!(format_symbol_name_for_diagnostic(numeric), r"\377");
    assert_ne!(
        format_symbol_name_for_diagnostic(raw_high_byte),
        format_symbol_name_for_diagnostic(numeric)
    );
    assert_eq!(format_symbol_name_for_diagnostic(intern("?")), r"\?");
}

/// Reader tokens have no caller-owned name object. Preserve GNU's source
/// encoding without adding a permanently rooted heap string for every token.
#[test]
fn reader_name_templates_preserve_first_encoding_without_gc_roots() {
    let mut registry = SymbolRegistry::new();
    let mb = LispString::from_utf8("reader-frozen-first-mb");
    let symbol = registry.intern_reader_name(mb, ReaderSymbolKind::Canonical);
    assert!(registry.resolve_name_template(symbol).is_multibyte());
    assert!(!registry.resolve_lisp_string(symbol).is_multibyte());
    let ub = LispString::from_unibyte_slice(b"reader-frozen-first-mb");
    assert_eq!(
        registry.intern_reader_name(ub.clone(), ReaderSymbolKind::Canonical),
        symbol
    );
    assert!(registry.resolve_name_template(symbol).is_multibyte());
    let uninterned =
        registry.intern_reader_name(ub, ReaderSymbolKind::Uninterned(SymbolLifetime::Permanent));
    assert_ne!(symbol, uninterned);
    assert!(!registry.resolve_name_template(uninterned).is_multibyte());
    let mut roots = Vec::new();
    registry.collect_name_value_roots(&mut roots, 42);
    assert!(roots.is_empty());
    assert!(registry.name_values.is_empty());
    assert!(registry.materialized_name_values.is_empty());
}

#[test]
fn reader_name_templates_round_trip_dump_without_changing_identity() {
    let mut registry = SymbolRegistry::new();
    let mb = registry.intern_reader_name(
        LispString::from_utf8("reader-dump-shared"),
        ReaderSymbolKind::Canonical,
    );
    let ub = registry.intern_reader_name(
        LispString::from_unibyte_slice(b"reader-dump-shared"),
        ReaderSymbolKind::Uninterned(SymbolLifetime::Permanent),
    );
    let declared = LispString::from_emacs_bytes_with_declared_chars(
        b"reader-dump-count".to_vec(),
        crate::heap_types::GnuDeclaredCharacterCount::try_from(7i128).unwrap(),
    );
    let supplied = registry.intern_reader_name(declared.clone(), ReaderSymbolKind::Canonical);
    let dump = registry.dump_symbol_table();
    let mut restored = SymbolRegistry::new();
    let remap = restored
        .restore_dump_symbol_table_with_flags(
            &dump.names,
            &dump.symbol_names,
            Some(&dump.canonical),
            Some(&dump.multibyte_ascii),
        )
        .unwrap();
    let restored_mb = remap.symbols[mb.0 as usize];
    let restored_ub = remap.symbols[ub.0 as usize];
    assert!(restored.resolve_name_template(restored_mb).is_multibyte());
    assert!(!restored.resolve_name_template(restored_ub).is_multibyte());
    assert_eq!(restored.name_id(restored_mb), restored.name_id(restored_ub));
    let restored_supplied = restored.resolve_name_template(remap.symbols[supplied.0 as usize]);
    assert_eq!(restored_supplied.schars(), declared.schars());
    assert_eq!(restored_supplied.as_bytes(), declared.as_bytes());
    // Restoring a dump cannot replace an already-created canonical name.
    let mut existing = SymbolRegistry::new();
    let first = existing.intern("reader-dump-shared");
    let existing_remap = existing
        .restore_dump_symbol_table_with_flags(
            &dump.names,
            &dump.symbol_names,
            Some(&dump.canonical),
            Some(&dump.multibyte_ascii),
        )
        .unwrap();
    assert_eq!(existing_remap.symbols[mb.0 as usize], first);
    assert!(!existing.resolve_name_template(first).is_multibyte());
}

#[test]
fn reader_name_materialization_preserves_encoding_identity_mutation_and_heap_ownership() {
    crate::test_utils::init_test_tracing();
    let symbol = intern_reader_name(LispString::from_utf8("reader-lazy-name-heap-ownership"));
    let mut first_heap = crate::tagged::gc::TaggedHeap::new();
    crate::tagged::gc::set_tagged_heap(&mut first_heap);
    let first_heap_id = crate::tagged::gc::current_tagged_heap_identity().unwrap();
    let mut roots = Vec::new();
    collect_symbol_name_gc_roots(&mut roots, first_heap_id);
    assert!(roots.is_empty());
    let first = materialize_symbol_name_value(symbol);
    assert!(first.as_lisp_string().unwrap().is_multibyte());
    assert_eq!(materialize_symbol_name_value(symbol).bits(), first.bits());
    // Same-char-count byte write: the value-layer primitive behind the former
    // builtin_aset setup; the assertions above/below are unchanged.
    first.set_string_byte_same_char_count(0, b'X');
    assert_eq!(
        resolve_lisp_visible_symbol_name(symbol).text().as_bytes()[0],
        b'X'
    );
    collect_symbol_name_gc_roots(&mut roots, first_heap_id);
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].bits(), first.bits());
    let mut second_heap = crate::tagged::gc::TaggedHeap::new();
    // SAFETY: bare `TaggedHeap` unit test switching heaps on this thread.
    unsafe { crate::tagged::gc::clear_tagged_heap_if_installed(&first_heap) };
    crate::tagged::gc::set_tagged_heap(&mut second_heap);
    let second_heap_id = crate::tagged::gc::current_tagged_heap_identity().unwrap();
    let second = materialize_symbol_name_value(symbol);
    assert_ne!(first.bits(), second.bits());
    assert!(second.as_lisp_string().unwrap().is_multibyte());
    assert_eq!(second.as_lisp_string().unwrap().as_bytes()[0], b'r');
    roots.clear();
    collect_symbol_name_gc_roots(&mut roots, second_heap_id);
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].bits(), second.bits());
}

#[test]
fn reader_name_templates_preserve_count_proof_independently_of_identity() {
    for supplied_first in [false, true] {
        let mut registry = SymbolRegistry::new();
        let computed = LispString::from_utf8("reader-proof-λ");
        let supplied = LispString::from_emacs_bytes_with_declared_chars(
            computed.as_bytes().to_vec(),
            crate::heap_types::GnuDeclaredCharacterCount::try_from(computed.schars() as i128)
                .unwrap(),
        );
        let (first, second) = if supplied_first {
            (supplied, computed)
        } else {
            (computed, supplied)
        };
        let expected_kind = second.character_count_kind();
        let first = registry.intern_reader_name(
            first,
            ReaderSymbolKind::Uninterned(SymbolLifetime::Permanent),
        );
        let second = registry.intern_reader_name(
            second,
            ReaderSymbolKind::Uninterned(SymbolLifetime::Permanent),
        );
        assert_eq!(registry.name_id(first), registry.name_id(second));
        assert_eq!(
            registry
                .resolve_name_template(second)
                .character_count_kind(),
            expected_kind
        );
    }
}

#[test]
fn prepare_thread_symbol_caches_reserves_the_symbol_span_with_headroom() {
    crate::test_utils::init_test_tracing();
    let symbol_span = global_symbol_registry().read().symbol_span();
    assert!(
        symbol_span > 0,
        "the process registry always holds the seeded nil/t/unbound symbols"
    );
    assert_eq!(
        symbol_cache_target(symbol_span),
        symbol_span + symbol_span / SYMBOL_CACHE_HEADROOM_DIVISOR,
        "the target is the span plus one bounded headroom slice"
    );
    assert_eq!(symbol_cache_target(0), 0);
    assert_eq!(
        symbol_cache_target(usize::MAX),
        usize::MAX,
        "the target saturates instead of overflowing"
    );
    prepare_thread_symbol_caches();
    SYMBOL_CACHE.with(|cache| {
        assert!(
            cache.borrow().capacity() >= symbol_cache_target(symbol_span),
            "the SymId cache must be reserved to the symbol span plus headroom"
        );
    });
}

/// A raw-byte symbol name is cached by `resolve_sym_lisp_string` without a
/// UTF-8 check. `resolve_sym` must not rebuild those bytes as `&str`. It
/// returns a lossy spelling, and a second call returns the same one.
#[test]
fn resolve_sym_raw_byte_name_is_not_a_str() {
    crate::test_utils::init_test_tracing();
    let name = unibyte_name(&[0xFF, 0xFE, 0x80]);
    let id = intern_lisp_string(&name);
    assert!(is_canonical_id(id), "the interned name is canonical");
    let stored = resolve_sym_lisp_string(id);
    assert!(
        stored.as_utf8_str().is_none(),
        "setup must keep a non-UTF-8 name, got {:?}",
        stored.as_bytes()
    );
    let spelled = resolve_sym(id);
    assert_eq!(spelled, "\u{FFFD}\u{FFFD}\u{FFFD}");
    assert_ne!(spelled.as_bytes(), stored.as_bytes());
    assert!(std::ptr::eq(spelled, resolve_sym(id)));
    assert!(stored.as_utf8_str().is_none());
}

#[test]
fn coding_property_well_known_ids_survive_isolated_unintern_and_reintern() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let keywords = [
        (WellKnown::KeywordCodingMnemonic, ":mnemonic"),
        (WellKnown::KeywordCodingDefaultChar, ":default-char"),
        (
            WellKnown::KeywordCodingAsciiCompatibleP,
            ":ascii-compatible-p",
        ),
        (
            WellKnown::KeywordCodingDecodeTranslationTable,
            ":decode-translation-table",
        ),
        (
            WellKnown::KeywordCodingEncodeTranslationTable,
            ":encode-translation-table",
        ),
        (
            WellKnown::KeywordCodingPostReadConversion,
            ":post-read-conversion",
        ),
        (
            WellKnown::KeywordCodingPreWriteConversion,
            ":pre-write-conversion",
        ),
        (WellKnown::KeywordCodingCategory, ":category"),
    ];
    for (offset, (keyword, spelling)) in keywords.into_iter().enumerate() {
        let original = keyword.id();
        assert_eq!(
            original.0,
            WellKnown::NsPowerOff.id().0 + 1 + offset as u32,
            "coding constants append after the previous final fixed ID"
        );
        assert_eq!(keyword.name(), spelling);
        assert_eq!(registry.lookup(spelling), Some(original));
        assert!(registry.is_canonical_id(original));
        assert!(registry.unintern_canonical_symbol(original));
        assert_eq!(registry.lookup(spelling), None);
        assert!(!registry.is_canonical_id(original));
        assert_eq!(registry.resolve(original), spelling);

        let fresh = registry.intern(spelling);
        assert_ne!(
            fresh, original,
            "a new obarray member cannot retarget QC identity"
        );
        assert_eq!(registry.lookup(spelling), Some(fresh));
        assert!(registry.is_canonical_id(fresh));
        assert_eq!(registry.resolve(fresh), spelling);
        assert_eq!(keyword.id(), original);
        assert_eq!(registry.resolve(keyword.id()), spelling);
        assert_eq!(registry.intern(spelling), fresh);
    }
}

#[test]
fn hash_table_well_known_ids_survive_isolated_unintern_and_reintern() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let syms = [
        (WellKnown::Eq, "eq"),
        (WellKnown::Eql, "eql"),
        (WellKnown::Equal, "equal"),
        (WellKnown::KeywordTest, ":test"),
        (WellKnown::KeywordSize, ":size"),
        (WellKnown::KeywordPurecopy, ":purecopy"),
        (WellKnown::KeywordRehashSize, ":rehash-size"),
        (WellKnown::KeywordRehashThreshold, ":rehash-threshold"),
        (WellKnown::KeywordWeakness, ":weakness"),
        (WellKnown::Key, "key"),
        (WellKnown::Value, "value"),
        (WellKnown::HashTableTest, "hash-table-test"),
        (WellKnown::KeyOrValue, "key-or-value"),
        (WellKnown::KeyAndValue, "key-and-value"),
    ];
    for (offset, (sym, spelling)) in syms.into_iter().enumerate() {
        let original = sym.id();
        assert_eq!(
            original.0,
            WellKnown::SetBufferMultibyte.id().0 + 1 + offset as u32,
            "hash-table WellKnown constants append after SetBufferMultibyte"
        );
        assert_eq!(sym.name(), spelling);
        assert_eq!(registry.lookup(spelling), Some(original));
        assert!(registry.unintern_canonical_symbol(original));
        let fresh = registry.intern(spelling);
        assert_ne!(
            fresh, original,
            "a new obarray member cannot retarget hash-table DEFSYM identity"
        );
        assert_eq!(sym.id(), original);
        assert_eq!(registry.resolve(sym.id()), spelling);
    }
    assert_eq!(
        crate::value::HashTableTest::from_sym_id(WellKnown::Eq.id()),
        Some(crate::value::HashTableTest::Eq)
    );
    assert_eq!(
        crate::value::HashTableWeakness::from_sym_id(WellKnown::KeyAndValue.id()),
        Some(crate::value::HashTableWeakness::KeyAndValue)
    );
    assert_eq!(
        crate::value::HashTableMakeKeyword::from_sym_id(WellKnown::KeywordTest.id()),
        Some(crate::value::HashTableMakeKeyword::Test)
    );
    assert_eq!(
        crate::value::hash_table_test_prop_sym_id(),
        WellKnown::HashTableTest.id()
    );
}

#[test]
fn native_plist_keyword_ids_survive_isolated_unintern_and_reintern() {
    crate::test_utils::init_test_tracing();
    let mut registry = SymbolRegistry::new();
    let roles = [
        (WellKnown::KeywordCodingName, ":name"),
        (WellKnown::KeywordCodingType, ":coding-type"),
        (WellKnown::KeywordCodingForUnibyte, ":for-unibyte"),
        (WellKnown::KeywordCodingDocstring, ":docstring"),
        (WellKnown::KeywordCodingEolType, ":eol-type"),
        (WellKnown::KeywordCodingCharsetList, ":charset-list"),
        (WellKnown::KeywordCodingMimeCharset, ":mime-charset"),
    ];
    for (offset, (role, spelling)) in roles.into_iter().enumerate() {
        let old = role.id();
        assert_eq!(
            old.0,
            WellKnown::KeywordCodingCategory.id().0 + 1 + offset as u32
        );
        assert_eq!(role.name(), spelling);
        assert_eq!(registry.lookup(spelling), Some(old));
        assert!(registry.unintern_canonical_symbol(old));
        assert_eq!(registry.lookup(spelling), None);
        assert!(!registry.is_canonical_id(old));
        let fresh = registry.intern(spelling);
        assert_ne!(old, fresh);
        assert_eq!(registry.lookup(spelling), Some(fresh));
        assert!(registry.is_canonical_id(fresh));
        assert_eq!(registry.resolve(old), spelling);
        assert_eq!(registry.resolve(fresh), spelling);
        assert_eq!(role.id(), old);
        assert_eq!(registry.intern(spelling), fresh);
    }
}

#[test]
fn is_keyword_id_invalidates_tls_cache_after_cross_thread_unintern() {
    crate::test_utils::init_test_tracing();
    let kw = intern(":c1b-cross-thread-unintern-kw");
    assert!(
        is_keyword_id(kw),
        "interned keyword must initially report true and populate TLS cache"
    );
    // Unintern on a DIFFERENT thread so THIS thread's `THREAD_CACHE_EPOCH`
    // stays stale relative to `symbol_registry_epoch`.
    let removed = std::thread::spawn(move || unintern_canonical_id(kw))
        .join()
        .expect("unintern thread");
    assert!(removed);
    assert!(
        !is_keyword_id(kw),
        "is_keyword_id must validate the TLS cache epoch instead of returning stale true"
    );
}

#[test]
fn symbol_name_id_invalidates_tls_cache_on_registry_epoch_bump() {
    crate::test_utils::init_test_tracing();
    let sym = intern("c1b-name-id-epoch-probe");
    let expected = symbol_name_id(sym);
    let bump_target = intern("c1b-name-id-epoch-bump-target");
    // Bump `symbol_registry_epoch` on a DIFFERENT thread so THIS thread's
    // `THREAD_CACHE_EPOCH` is stale when `symbol_name_id` runs next.
    let removed = std::thread::spawn(move || unintern_canonical_id(bump_target))
        .join()
        .expect("epoch bump thread");
    assert!(removed);
    let global_epoch = symbol_registry_epoch_value();
    assert_eq!(symbol_name_id(sym), expected);
    let tls_epoch = THREAD_CACHE_EPOCH.with(Cell::get);
    assert_eq!(
        tls_epoch, global_epoch,
        "symbol_name_id must refresh THREAD_CACHE_EPOCH before reading SYMBOL_CACHE"
    );
}

fn assert_published_matches_registry(label: &str) {
    let registry = super::global_symbol_registry().read();
    for index in 0..registry.symbol_span() {
        let id = SymId(index as u32);
        assert_eq!(
            super::canonical_index::published(id),
            Some(registry.is_canonical_id(id)),
            "{label}: published bit disagrees for id {index}"
        );
    }
}

#[test]
fn gc_canonical_flag_matches_registry_for_intern_unintern_and_make_symbol() {
    crate::test_utils::init_test_tracing();
    let interned = intern("gc-canonical-flag-interned-match");
    assert!(super::is_canonical_id_for_gc(interned));
    let made = make_collectable_uninterned_symbol_with_name_value(
        crate::tagged::value::TaggedValue::string("gc-canonical-flag-collectable"),
    );
    assert!(!super::is_canonical_id_for_gc(made));
    let permanent = make_uninterned_symbol("gc-canonical-flag-permanent");
    assert!(!super::is_canonical_id_for_gc(permanent));
    let permanent_lisp =
        make_uninterned_symbol_lisp_string(&unibyte_name(b"gc-canonical-flag-permanent-lisp"));
    assert!(!super::is_canonical_id_for_gc(permanent_lisp));
    let permanent_value = make_uninterned_symbol_with_name_value(
        crate::tagged::value::TaggedValue::string("gc-canonical-flag-permanent-value"),
    );
    assert!(!super::is_canonical_id_for_gc(permanent_value));
    let reader = make_uninterned_reader_symbol(crate::heap_types::LispString::from_unibyte(
        b"gc-canonical-flag-reader".to_vec(),
    ));
    assert!(!super::is_canonical_id_for_gc(reader));
    let fresh = super::parallel::commit_fresh_canonical_for_test(
        crate::tagged::value::TaggedValue::string("gc-canonical-flag-fresh-commit"),
    );
    assert!(super::is_canonical_id_for_gc(fresh));
    let dumped = restore_runtime_interner(
        &[unibyte_name(b"gc-canonical-flag-dump-restore")],
        &[0],
        Some(&[true]),
    )
    .expect("dump restore");
    assert!(super::is_canonical_id_for_gc(dumped.symbols[0]));
    assert_published_matches_registry("after intern, make-symbol, fresh commit, and dump restore");
    assert!(unintern_canonical_id(interned));
    assert!(!super::is_canonical_id_for_gc(interned));
    assert_published_matches_registry("after unintern");
}

#[test]
fn gc_canonical_check_does_not_wait_on_the_registry_write_lock() {
    crate::test_utils::init_test_tracing();
    let interned = intern("gc-canonical-flag-does-not-wait-on-registry-write");
    let collectable = make_collectable_uninterned_symbol_with_name_value(
        crate::tagged::value::TaggedValue::string("gc-canonical-flag-blocked-collectable"),
    );
    let cleared = intern("gc-canonical-flag-cleared-under-lock");
    assert!(unintern_canonical_id(cleared));

    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = super::reclaim::hold_symbol_registry_write_for_test();
        locked_tx.send(()).expect("write lock acquired");
        let _ = release_rx.recv();
    });
    locked_rx.recv().expect("registry write holder");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        done_tx
            .send((
                super::is_canonical_id_for_gc(interned),
                super::is_canonical_id_for_gc(NIL_SYM_ID),
                super::is_canonical_id_for_gc(UNBOUND_SYM_ID),
                super::is_canonical_id_for_gc(collectable),
                super::is_canonical_id_for_gc(cleared),
            ))
            .expect("send canonical answers");
    });
    let result = done_rx.recv_timeout(std::time::Duration::from_secs(10));
    let _ = release_tx.send(());
    holder.join().expect("registry write holder");
    worker.join().expect("canonical check");
    assert_eq!(
        result.expect("gc canonical check blocked on the registry write lock"),
        (true, true, false, false, false)
    );
}

/// Measurement switch. Unset, each row stays a small correctness check.
/// `NEOMACS_CANONICAL_IR=1` runs the sizes reported to the lane.
fn canonical_ir_heavy() -> bool {
    std::env::var_os("NEOMACS_CANONICAL_IR").is_some()
}

#[test]
fn canonical_ir_mark_scan() {
    crate::test_utils::init_test_tracing();
    let heavy = canonical_ir_heavy();
    let count = if heavy { 4096 } else { 32 };
    let scans = if heavy { 2000 } else { 2 };
    let mut ids = Vec::with_capacity(count);
    for index in 0..count {
        ids.push(intern(&format!("gc-canonical-ir-mark-{index}")));
    }
    let mut hits = 0u64;
    for _ in 0..scans {
        for id in &ids {
            if super::is_canonical_id_for_gc(*id) {
                hits += 1;
            }
        }
    }
    assert_eq!(hits, (count as u64) * (scans as u64));
    eprintln!("canonical_ir_mark_scan ids={count} scans={scans} hits={hits}");
}

#[test]
fn canonical_ir_alloc_symbol() {
    crate::test_utils::init_test_tracing();
    let count = if canonical_ir_heavy() { 20_000 } else { 8 };
    for index in 0..count {
        let id = intern(&format!("gc-canonical-ir-alloc-{index}"));
        assert!(super::is_canonical_id_for_gc(id));
    }
    eprintln!("canonical_ir_alloc_symbol count={count}");
}

#[test]
fn canonical_ir_pdump_load() {
    crate::test_utils::init_test_tracing();
    let count = if canonical_ir_heavy() { 18_000 } else { 4 };
    let names: Vec<_> = (0..count)
        .map(|index| unibyte_name(format!("gc-canonical-ir-dump-{index}").as_bytes()))
        .collect();
    let symbol_names: Vec<u32> = (0..count as u32).collect();
    let flags = vec![true; count];
    let restored = restore_runtime_interner(&names, &symbol_names, Some(&flags))
        .expect("pdump symbol table restores");
    assert_eq!(restored.symbols.len(), count);
    assert!(super::is_canonical_id_for_gc(restored.symbols[0]));
    assert!(super::is_canonical_id_for_gc(restored.symbols[count - 1]));
    eprintln!("canonical_ir_pdump_load symbols={count}");
}

/// Regression for the review's MEDIUM: a restore that fails after some
/// symbols are registered must leave every registered id published, because
/// registration and publication are one transition inside the batch's
/// section.
#[test]
fn failed_restore_publishes_every_registered_id() {
    crate::test_utils::init_test_tracing();
    let names = [
        unibyte_name(b"gc-v3-failed-restore-a"),
        unibyte_name(b"gc-v3-failed-restore-b"),
    ];
    // Slots 0 and 2 both claim canonical status for `a`, so the restore fails
    // after slots 0 and 1 were registered.
    let error = restore_runtime_interner(&names, &[0, 1, 0], Some(&[true, true, true]))
        .expect_err("the duplicate canonical slot must fail the restore");
    assert!(
        error.contains("canonical symbol slots"),
        "unexpected restore error: {error}"
    );
    let registry = super::global_symbol_registry().read();
    for name in ["gc-v3-failed-restore-a", "gc-v3-failed-restore-b"] {
        let id = registry
            .lookup(name)
            .unwrap_or_else(|| panic!("{name} was registered before the error"));
        assert_eq!(
            super::canonical_index::published(id),
            Some(true),
            "a registered id must not stay published as false: {name}"
        );
        assert!(
            super::is_canonical_id_for_gc(id),
            "the collector read must agree with the registry: {name}"
        );
        assert!(
            registry
                .symbols
                .get(id)
                .expect("registered slot")
                .canonical
                .get(),
            "the slot bit must agree with the registry: {name}"
        );
    }
}

/// The reviewer's concurrent-reader probe: collector reads on four threads
/// stay correct while the main thread runs whole-table restores. The readers
/// may fall back to the recursive registry answer while a section is open;
/// their answers must never change.
#[test]
fn concurrent_collector_reads_stay_correct_across_restores() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    crate::test_utils::init_test_tracing();
    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicU64::new(0));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let stop = Arc::clone(&stop);
        let reads = Arc::clone(&reads);
        readers.push(std::thread::spawn(move || {
            let well_known = [intern("nil"), intern("t"), intern("unbound")];
            while !stop.load(Ordering::Relaxed) {
                for &id in &well_known {
                    assert!(
                        super::is_canonical_id_for_gc(id),
                        "a well-known id read non-canonical during a restore"
                    );
                    reads.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    const RESTORES: usize = 4;
    const NAMES: usize = 20_000;
    for restore_index in 0..RESTORES {
        let names: Vec<_> = (0..NAMES)
            .map(|index| unibyte_name(format!("gc-v3-race-{restore_index}-{index}").as_bytes()))
            .collect();
        let symbol_names: Vec<u32> = (0..NAMES as u32).collect();
        let flags: Vec<bool> = (0..NAMES).map(|index| index % 3 != 0).collect();
        let restored = restore_runtime_interner(&names, &symbol_names, Some(&flags))
            .expect("the race restore succeeds");
        for (index, &id) in restored.symbols.iter().enumerate() {
            assert_eq!(
                super::canonical_index::published(id),
                Some(flags[index]),
                "restored id {index} must publish its canonical bit"
            );
            assert_eq!(
                super::is_canonical_id_for_gc(id),
                flags[index],
                "the collector answer must match the restored bit for {index}"
            );
        }
    }
    stop.store(true, Ordering::Relaxed);
    for reader in readers {
        reader.join().expect("reader thread");
    }
    let total = reads.load(Ordering::Relaxed);
    assert!(total > 0, "the readers ran");
    eprintln!("gc_v3_concurrent_reads={total}");
}

#[test]
fn canonical_ir_make_symbol() {
    crate::test_utils::init_test_tracing();
    let count = if canonical_ir_heavy() { 20_000 } else { 8 };
    for index in 0..count {
        let id = make_uninterned_symbol(&format!("gc-canonical-ir-make-{index}"));
        assert!(!super::is_canonical_id_for_gc(id));
    }
    eprintln!("canonical_ir_make_symbol count={count}");
}

#[test]
fn gc_canonical_flag_agrees_under_concurrent_intern_and_unintern() {
    crate::test_utils::init_test_tracing();
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};

    const WRITERS: usize = 4;
    const READERS: usize = 4;
    const INTERNS: usize = 3000;
    const INTERNED: u32 = 1;
    const UNINTERNING: u32 = 2;
    const UNINTERNED: u32 = 3;

    struct Row {
        phase: AtomicU32,
        id: AtomicU32,
    }

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let table: Arc<Vec<Vec<Arc<Row>>>> = Arc::new(
        (0..WRITERS)
            .map(|_| {
                (0..INTERNS)
                    .map(|_| {
                        Arc::new(Row {
                            phase: AtomicU32::new(0),
                            id: AtomicU32::new(u32::MAX),
                        })
                    })
                    .collect()
            })
            .collect(),
    );
    let start = Arc::new(Barrier::new(WRITERS + READERS));
    let stop = Arc::new(AtomicBool::new(false));
    let checks = Arc::new(AtomicU64::new(0));
    let lockfree = Arc::new(AtomicU64::new(0));

    let mut readers = Vec::with_capacity(READERS);
    for _ in 0..READERS {
        let table = Arc::clone(&table);
        let start = Arc::clone(&start);
        let stop = Arc::clone(&stop);
        let checks = Arc::clone(&checks);
        let lockfree = Arc::clone(&lockfree);
        readers.push(std::thread::spawn(move || {
            start.wait();
            while !stop.load(Ordering::Acquire) {
                for rows in table.iter() {
                    for row in rows {
                        let phase = row.phase.load(Ordering::Acquire);
                        if phase != INTERNED && phase != UNINTERNED {
                            continue;
                        }
                        let id = SymId(row.id.load(Ordering::Acquire));
                        if super::canonical_index::published(id).is_some() {
                            lockfree.fetch_add(1, Ordering::Relaxed);
                        }
                        let bit = super::is_canonical_id_for_gc(id);
                        if row.phase.load(Ordering::Acquire) != phase {
                            continue;
                        }
                        checks.fetch_add(1, Ordering::Relaxed);
                        match phase {
                            INTERNED => assert!(bit, "stale false while interned id {}", id.0),
                            UNINTERNED => {
                                assert!(!bit, "stale true after unintern of id {}", id.0)
                            }
                            _ => {}
                        }
                    }
                }
            }
        }));
    }

    let mut writers = Vec::with_capacity(WRITERS);
    for (writer, rows) in table.iter().cloned().enumerate() {
        let start = Arc::clone(&start);
        writers.push(std::thread::spawn(move || {
            start.wait();
            for (index, row) in rows.iter().enumerate() {
                let id = intern(&format!("gcfix-r2-{nonce}-w{writer}-{index}"));
                row.id.store(id.0, Ordering::Release);
                row.phase.store(INTERNED, Ordering::Release);
                let made = make_uninterned_symbol(&format!("gcfix-r2-{nonce}-u{writer}-{index}"));
                assert!(!super::is_canonical_id_for_gc(made));
                if index % 2 == 0 {
                    row.phase.store(UNINTERNING, Ordering::Release);
                    assert!(unintern_canonical_id(id));
                    row.phase.store(UNINTERNED, Ordering::Release);
                }
                if index % 500 == 0 {
                    assert_published_matches_registry("stress sweep");
                }
            }
        }));
    }

    for writer in writers {
        writer.join().expect("canonical stress writer");
    }
    assert_published_matches_registry("after stress writers");
    stop.store(true, Ordering::Release);
    for reader in readers {
        reader.join().expect("canonical stress reader");
    }
    let checks = checks.load(Ordering::Relaxed);
    let lockfree = lockfree.load(Ordering::Relaxed);
    eprintln!("canonical_stress checks={checks} lockfree={lockfree}");
    assert!(
        checks > 10_000,
        "stress readers observed {checks} stable phases"
    );
    assert!(lockfree > 0, "stress readers never took the lock-free path");
}

#[test]
fn canonical_batch_snapshot_agrees_with_point_lookup() {
    let canonical = intern("canonical-batch-snapshot-canonical-sym");
    let uninterned = make_uninterned_symbol("canonical-batch-snapshot-uninterned-sym");
    let batch = super::CanonicalBatchSnapshot::try_begin()
        .expect("no concurrent publication should allow batch snapshot");
    let canonical_spec = batch.is_canonical_speculative(canonical);
    let uninterned_spec = batch.is_canonical_speculative(uninterned);
    if batch.is_consistent() {
        assert_eq!(canonical_spec, Some(true));
        assert_eq!(uninterned_spec, Some(false));
        assert_eq!(
            super::is_canonical_id_for_gc(canonical),
            canonical_spec.unwrap()
        );
        assert_eq!(
            super::is_canonical_id_for_gc(uninterned),
            uninterned_spec.unwrap()
        );
    }
}

#[test]
fn symbol_slot_name_word_reader_matches_point_lookup() {
    let s1 = intern("slot-name-word-reader-alpha");
    let s2 = make_uninterned_symbol("slot-name-word-reader-beta");
    let reader = super::open_symbol_slot_name_word_reader();
    assert_eq!(reader.name_word(s1), super::symbol_slot_name_word(s1));
    assert_eq!(reader.name_word(s2), super::symbol_slot_name_word(s2));
}

#[test]
fn multibyte_ascii_atom_avoids_reader_name_storage_and_materializes_multibyte() {
    let mut registry = SymbolRegistry::new();
    let initial_reader_len = registry.reader_name_storage.len();
    let sym = registry.intern_reader_name(
        LispString::from_utf8("multibyte-ascii-no-dup-storage"),
        ReaderSymbolKind::Canonical,
    );
    assert_eq!(
        registry.reader_name_storage.len(),
        initial_reader_len,
        "multibyte-ASCII reader symbol must not duplicate bytes into reader_name_storage"
    );
    assert!(registry.resolve_name_template(sym).is_multibyte());
    assert!(!registry.resolve_lisp_string(sym).is_multibyte());

    let dump = registry.dump_symbol_table();
    assert!(
        dump.multibyte_ascii
            .get(sym.0 as usize)
            .copied()
            .unwrap_or(false),
        "dump must flag multibyte-ASCII symbols via multibyte_ascii metadata"
    );
}

#[test]
fn restore_rejects_multibyte_ascii_flag_on_non_ascii_atom() {
    let mut registry = SymbolRegistry::new();
    let raw_unibyte = vec![LispString::from_unibyte(vec![0xff])];
    let err = registry
        .restore_dump_symbol_table_with_flags(&raw_unibyte, &[0], Some(&[true]), Some(&[true]))
        .unwrap_err();
    assert!(
        err.contains("multibyte_ascii"),
        "expected multibyte_ascii error, got {err}"
    );

    let mut registry2 = SymbolRegistry::new();
    let utf8_non_ascii = vec![LispString::from_utf8("λ")];
    let err2 = registry2
        .restore_dump_symbol_table_with_flags(&utf8_non_ascii, &[0], Some(&[false]), Some(&[true]))
        .unwrap_err();
    assert!(
        err2.contains("multibyte_ascii"),
        "expected multibyte_ascii error, got {err2}"
    );
}
