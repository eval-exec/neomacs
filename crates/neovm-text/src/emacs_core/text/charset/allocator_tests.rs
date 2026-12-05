use super::*;

fn define(registry: &mut CharsetRegistry, name: &str, mule: Option<i64>) -> SymId {
    // A definition's incoming ID is not a request for a physical slot.
    let mut info = CharsetRegistry::make_default(777, name);
    info.emacs_mule_id = mule;
    let identity = info.name;
    registry.define_charset(info).unwrap();
    identity
}

#[test]
fn sequential_slots_ignore_wire_ids_and_survive_alias_redefinition_and_growth() {
    crate::test_utils::init_test_tracing();
    let mut registry = CharsetRegistry::new();
    assert_eq!(registry.next_id, 5);
    for (id, name) in ["ascii", "iso-8859-1", "unicode", "emacs", "eight-bit"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(registry.physical_identity(id as i64), Some(intern(name)));
    }
    assert!(!registry.contains("latin-iso8859-1"));
    assert!(!registry.contains("unicode-bmp"));

    let a = define(&mut registry, "allocator-first", Some(251));
    let b = define(&mut registry, "allocator-second", Some(251));
    assert_eq!((registry.id(a), registry.id(b)), (Some(5), Some(6)));
    let alias = intern("allocator-captured");
    registry.define_alias(alias, a);
    registry.define_alias(a, b);
    // The alias still captured slot5. Defining through it replaces that slot,
    // while the original public name now resolves slot6; neither burns an ID.
    define(&mut registry, "allocator-captured", Some(250));
    registry.set_priority(&[b, alias]);
    assert_eq!(registry.id(alias), Some(5));
    assert_eq!(registry.id(a), Some(6));
    assert_eq!(registry.physical_identity(5), Some(a));
    assert_eq!(registry.next_id, 7);

    // Cross GNU's initial capacity190 without changing any older identity.
    for expected in 7..205 {
        let name = format!("allocator-growth-{expected}");
        let identity = define(&mut registry, &name, None);
        assert_eq!(registry.id(identity), Some(expected));
        assert_eq!(registry.physical_identity(expected), Some(identity));
    }
    let mut restored = CharsetRegistry::restore(registry.snapshot());
    assert_eq!(restored.physical_ids, registry.physical_ids);
    assert_eq!(restored.next_id, 205);
    assert_eq!(restored.physical_identity(5), Some(a));
    assert_eq!(restored.id(alias), Some(5));
    let next = define(&mut restored, "allocator-after-restore", None);
    assert_eq!(restored.id(next), Some(205));

    CHARSET_REGISTRY.with(|slot| *slot.borrow_mut() = restored);
    reset_charset_registry();
    assert_eq!(charset_sym_by_id(5), None);
    assert_eq!(charset_sym_by_id(205), None);
    assert_eq!(charset_sym_by_id(-1), None);
    assert_eq!(charset_sym_by_id(i64::MAX), None);
    CHARSET_REGISTRY.with(|slot| assert_eq!(slot.borrow().next_id, 5));
}

#[test]
fn sparse_fixture_slots_and_alias_mirrors_restore_without_numeric_retargeting() {
    crate::test_utils::init_test_tracing();
    let mut registry = CharsetRegistry::new();
    let mut info = CharsetRegistry::make_default(900, "allocator-raw");
    let physical = info.name;
    registry.register(info.clone());
    let alias = intern("allocator-raw-alias");
    registry.define_alias(alias, physical);
    // A legacy raw alias mirror has its own shape entry but no physical slot.
    info.name = alias;
    info.method = CharsetMethod::Offset(0x1000);
    registry.register(info);
    assert_eq!(registry.physical_identity(900), Some(physical));
    assert_eq!(registry.physical_identity(899), None);
    assert_eq!(registry.next_id, 901);

    // Rebinding the real slot's public name cannot erase numeric membership.
    registry.define_alias(physical, intern("unicode"));
    let snapshot = registry.snapshot();
    assert!(matches!(
        &registry.charsets[&alias].method,
        CharsetMethod::Offset(0x1000)
    ));
    assert!(matches!(
        &snapshot
            .charsets
            .iter()
            .find(|info| info.name == alias)
            .unwrap()
            .method,
        CharsetMethodSnapshot::Offset(0)
    ));
    let mut restored = CharsetRegistry::restore(snapshot);
    assert_eq!(restored.physical_ids, registry.physical_ids);
    assert_eq!(restored.physical_identity(900), Some(physical));
    assert_eq!(restored.id(physical), Some(2));
    assert_eq!(restored.id(alias), Some(900));
    let next = define(&mut restored, "allocator-after-sparse", None);
    assert_eq!(restored.id(next), Some(901));
    // A raw replacement of the same physical identity keeps its old index.
    let replacement = CharsetRegistry::make_default(950, "allocator-after-sparse");
    restored.register(replacement);
    assert_eq!(restored.id(next), Some(901));
    assert_eq!(restored.physical_identity(950), None);
    assert_eq!(restored.next_id, 902);
    CHARSET_REGISTRY.with(|slot| *slot.borrow_mut() = restored);
    assert_eq!(charset_sym_by_id(900), Some(physical));
    assert_eq!(charset_physical_id(physical), Some(900));
    assert_eq!(charset_id_of(physical), Some(2));
    assert_eq!(charset_sym_by_id(901), Some(next));
    reset_charset_registry();
}

#[test]
fn exhausted_physical_frontier_does_not_mutate_registry() {
    crate::test_utils::init_test_tracing();
    let mut registry = CharsetRegistry::new();
    registry.next_id = MAX_CHARSET_COUNT;
    let before = registry.physical_ids.clone();
    let info = CharsetRegistry::make_default(0, "allocator-exhausted");
    assert!(registry.define_charset(info).is_err());
    assert_eq!(registry.next_id, MAX_CHARSET_COUNT);
    assert_eq!(registry.physical_ids, before);
    assert!(!registry.contains("allocator-exhausted"));
    // Existing definitions remain replaceable when new slots are exhausted.
    define(&mut registry, "ascii", Some(0));
    assert_eq!(registry.next_id, MAX_CHARSET_COUNT);
    assert_eq!(registry.physical_identity(0), Some(intern("ascii")));
}

#[test]
fn repeated_snapshot_rebuilds_rebound_alias_mirrors_and_keeps_physical_slots() {
    crate::test_utils::init_test_tracing();
    let mut registry = CharsetRegistry::new();
    let a = define(&mut registry, "allocator-cycle-a", Some(251));
    let b = define(&mut registry, "allocator-cycle-b", Some(250));
    let alias = intern("allocator-cycle-alias");
    registry.define_alias(alias, a);
    let first = registry.snapshot();
    let expected_mule_tables = first.emacs_mule_tables;
    assert_eq!(
        first
            .charsets
            .iter()
            .find(|info| info.name == alias)
            .unwrap()
            .id,
        5
    );

    let mut restored = CharsetRegistry::restore(first);
    // The restored mirror remains stale in memory. Public lookup already
    // follows B; a second snapshot must regenerate the mirror from B too.
    assert_eq!(restored.charsets[&alias].id, 5);
    restored.define_alias(alias, b);
    restored.define_alias(a, b);
    assert_eq!(restored.id(alias), Some(6));
    let second = restored.snapshot();
    assert_eq!(second.next_id, 7);
    for (name, id) in [(a, 5), (b, 6), (alias, 6)] {
        let entries: Vec<_> = second
            .charsets
            .iter()
            .filter(|info| info.name == name)
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, id);
    }
    assert_eq!(second.emacs_mule_tables, expected_mule_tables);

    let mut twice_restored = CharsetRegistry::restore(second);
    assert_eq!(twice_restored.charsets[&alias].id, 6);
    assert_eq!(twice_restored.id(a), Some(6));
    assert_eq!(twice_restored.physical_identity(5), Some(a));
    assert_eq!(twice_restored.physical_identity(6), Some(b));
    let next = define(&mut twice_restored, "allocator-cycle-next", None);
    assert_eq!(twice_restored.id(next), Some(7));
    assert_eq!(twice_restored.physical_identity(7), Some(next));
    assert_eq!(twice_restored.next_id, 8);
}
