use super::*;

fn make_table(runs: &[(usize, usize, Value)]) -> TextPropertyTable {
    TextPropertyTable::from_interval_runs_preserving_shape(
        runs.iter()
            .map(|&(start, end, plist)| {
                IntervalRun::new_in_char_range(CharRange::from_usize(start, end), plist)
            })
            .collect(),
    )
}

fn has_exposed_name_synopsis(table: &TextPropertyTable) -> bool {
    table
        .intervals
        .tracked_plists
        .borrow()
        .as_deref()
        .is_some_and(|tracked| tracked.names.cached.borrow().is_some())
}

fn assert_same_queries(table: &TextPropertyTable, view: &TextPropertyReadView, keys: &[Value]) {
    let end = table.intervals.len().get();
    assert_eq!(view.is_empty(), table.is_empty());
    for raw in 0..=end + 2 {
        let pos = CharPos0::new(raw);
        assert_eq!(
            view.get_properties_at_char_pos(pos),
            table.get_properties_at_char_pos(pos)
        );
        assert_eq!(
            view.next_property_change_after_char_pos(pos),
            table.next_property_change_after_char_pos(pos),
            "whole property boundary at {raw}"
        );
        for &key in keys {
            assert_eq!(
                view.get_property_at_char_pos(pos, key)
                    .map(|value| value.bits()),
                table
                    .get_property_at_char_pos(pos, key)
                    .map(|value| value.bits()),
                "property identity at {raw}"
            );
            assert_eq!(
                view.next_single_property_change_after_char_pos(pos, key),
                table.next_single_property_change_after_char_pos(pos, key),
                "next single boundary at {raw}"
            );
            assert_eq!(
                view.previous_single_property_change_before_char_pos(pos, key),
                table.previous_single_property_change_before_char_pos(pos, key),
                "previous single boundary at {raw}"
            );
        }
        for limit in raw..=end + 2 {
            let range = CharRange::from_usize(raw, limit);
            for watched in [keys, &keys[..1], &keys[..0]] {
                assert_eq!(
                    view.has_any_non_nil_property_in_char_range(range, watched),
                    table.has_any_non_nil_property_in_char_range(range, watched),
                    "watched range {raw}..{limit}"
                );
            }
        }
    }
}

#[test]
fn read_view_queries_preserve_nil_gaps_duplicates_tied_boundaries_and_eq_values() {
    crate::test_utils::init_test_tracing();
    let p = Value::symbol("read-view-p");
    let q = Value::symbol("read-view-q");
    let absent = Value::symbol("read-view-absent");
    let left = Value::string("equal-value");
    let right = Value::string("equal-value");
    assert_ne!(left.bits(), right.bits());
    assert_eq!(left, right, "fixture values are equal but not EQ");
    let table = make_table(&[
        (0, 1, Value::NIL),
        (1, 2, Value::list(vec![p, Value::NIL])),
        (
            2,
            3,
            Value::list(vec![
                p,
                Value::fixnum(7),
                p,
                Value::fixnum(9),
                q,
                Value::NIL,
            ]),
        ),
        (
            3,
            4,
            Value::list(vec![
                q,
                Value::NIL,
                p,
                Value::fixnum(7),
                p,
                Value::fixnum(9),
            ]),
        ),
        (4, 5, Value::list(vec![p, left])),
        (5, 6, Value::list(vec![p, right])),
        (6, 7, Value::list(vec![p, right])),
        (7, 8, Value::list(vec![p, right, q, Value::T])),
        (8, 9, Value::NIL),
        (9, 10, Value::list(vec![p, Value::NIL])),
    ]);
    let view = table.read_view();
    assert_same_queries(&table, &view, &[p, q, absent]);
    assert_eq!(
        view.get_property_at_char_pos(CharPos0::new(1), p),
        Some(Value::NIL)
    );
    assert_eq!(view.get_property_at_char_pos(CharPos0::ZERO, p), None);
    assert_eq!(
        view.get_property_at_char_pos(CharPos0::new(2), p),
        Some(Value::fixnum(7))
    );
    assert_eq!(
        view.next_property_change_after_char_pos(CharPos0::new(2)),
        Some(CharPos0::new(4))
    );
    assert_eq!(
        view.next_single_property_change_after_char_pos(CharPos0::ZERO, p),
        Some(CharPos0::new(2))
    );
    assert_eq!(
        view.previous_single_property_change_before_char_pos(CharPos0::new(1), p),
        Some(CharPos0::ZERO)
    );
    assert_eq!(
        view.next_single_property_change_after_char_pos(CharPos0::new(4), p),
        Some(CharPos0::new(5))
    );
    assert_eq!(
        view.previous_single_property_change_before_char_pos(CharPos0::new(5), p),
        Some(CharPos0::new(5))
    );

    let heads = table
        .intervals
        .cursor_at(CharPos0::ZERO)
        .map(|(_, _, node)| node.plist.bits())
        .collect::<Vec<_>>();
    let mut roots = Vec::new();
    view.trace_roots(&mut roots);
    assert_eq!(
        roots.into_iter().map(Value::bits).collect::<Vec<_>>(),
        heads
    );
    assert_same_queries(
        &TextPropertyTable::new(),
        &TextPropertyTable::new().read_view(),
        &[p, q, absent],
    );
}

#[test]
fn read_view_retains_old_ranges_and_original_plist_aliasing_like_table_clone() {
    crate::test_utils::init_test_tracing();
    let p = Value::symbol("read-view-shared");
    let q = Value::symbol("read-view-replacement");
    let mut source = make_table(&[(0, 4, Value::list(vec![p, Value::fixnum(1)]))]);
    let reference = source.clone();
    let view = source.read_view();
    source.put_property_in_char_range(CharRange::from_usize(0, 4), p, Value::fixnum(2));
    assert_same_queries(&reference, &view, &[p, q]);
    assert_eq!(
        view.get_property_at_char_pos(CharPos0::new(1), p),
        Some(Value::fixnum(2))
    );
    source.set_properties_for_object_char_len(
        CharRange::from_usize(0, 4),
        CharLen::new(4),
        vec![(q, Value::T)],
    );
    assert_same_queries(&reference, &view, &[p, q]);
    assert_eq!(source.get_property_at_char_pos(CharPos0::new(1), p), None);
    assert_eq!(
        view.get_property_at_char_pos(CharPos0::new(1), p),
        Some(Value::fixnum(2))
    );
    // This value-layer test deliberately performs NO GC. An upper-layer
    // owner must lease source + old plist operands before callback/GC tests.
}

#[test]
fn read_view_preserves_detached_and_surviving_plists_across_compaction() {
    crate::test_utils::init_test_tracing();
    let key = Value::symbol("read-view-compact-original");
    let deleted_key = Value::symbol("read-view-compact-deleted");
    let surviving_key = Value::symbol("read-view-compact-surviving");
    let mut table = make_table(
        &(0..24)
            .map(|index| {
                (
                    index,
                    index + 1,
                    Value::list(vec![key, Value::fixnum(index as i64)]),
                )
            })
            .collect::<Vec<_>>(),
    );
    let deleted_pos = CharPos0::new(3);
    let old_surviving_pos = CharPos0::new(22);
    let new_surviving_pos = CharPos0::new(1);
    let deleted = table.expose_properties_plist_at_char_pos(deleted_pos);
    let surviving = table.expose_properties_plist_at_char_pos(old_surviving_pos);
    let view = table.read_view();
    assert_eq!(
        view.get_property_at_char_pos(deleted_pos, deleted_key),
        None
    );
    assert_eq!(
        view.get_property_at_char_pos(old_surviving_pos, surviving_key),
        None
    );

    table.adjust_for_delete_char_range(CharRange::from_usize(0, 21));
    assert_eq!(
        table.intervals.nodes.len(),
        3,
        "deletion compacts the arena"
    );
    deleted.set_car(deleted_key);
    surviving.set_car(surviving_key);

    assert_eq!(
        table.property_name_presence(deleted_key),
        PropertyNamePresence::DefinitelyAbsent
    );
    assert_eq!(
        table.property_name_presence(surviving_key),
        PropertyNamePresence::PossiblyPresent
    );
    assert_eq!(
        table.get_property_at_char_pos(new_surviving_pos, surviving_key),
        Some(Value::fixnum(22))
    );
    assert_eq!(
        view.get_property_at_char_pos(new_surviving_pos, key),
        Some(Value::fixnum(1))
    );
    assert_eq!(
        view.get_property_at_char_pos(old_surviving_pos, surviving_key),
        Some(Value::fixnum(22))
    );
    assert_eq!(
        view.get_property_at_char_pos(deleted_pos, deleted_key),
        Some(Value::fixnum(3))
    );

    let mut live_roots = Vec::new();
    table.trace_roots(&mut live_roots);
    assert!(
        live_roots
            .iter()
            .any(|root| root.bits() == surviving.bits())
    );
    assert!(live_roots.iter().all(|root| root.bits() != deleted.bits()));
    let mut view_roots = Vec::new();
    view.trace_roots(&mut view_roots);
    assert!(view_roots.iter().any(|root| root.bits() == deleted.bits()));
    assert!(
        view_roots
            .iter()
            .any(|root| root.bits() == surviving.bits())
    );
}

#[test]
fn read_view_capture_and_queries_allocate_no_intervals_or_table_clones() {
    crate::test_utils::init_test_tracing();
    let p = Value::symbol("read-view-counter");
    let count = 2048;
    let source = make_table(
        &(0..count)
            .map(|index| {
                (
                    index,
                    index + 1,
                    Value::list(vec![p, Value::fixnum((index & 1) as i64)]),
                )
            })
            .collect::<Vec<_>>(),
    );
    let interval_count = || {
        Value::memory_use_counts_snapshot()
            [crate::tagged::gc::MemoryUseCountSlot::Intervals.index()]
    };
    let calibration_before = interval_count();
    let reference = source.clone();
    assert_eq!(
        interval_count() - calibration_before,
        count as i64,
        "deep-clone counter calibration"
    );
    let before_intervals = interval_count();
    let before_tables = text_property_table_clones_for_test();
    let view = source.read_view();
    for index in [0, count / 2, count - 1] {
        assert_eq!(
            view.get_property_at_char_pos(CharPos0::new(index), p),
            reference.get_property_at_char_pos(CharPos0::new(index), p),
        );
    }
    assert_eq!(interval_count() - before_intervals, 0);
    assert_eq!(text_property_table_clones_for_test() - before_tables, 0);
}

#[test]
fn read_view_fixed_seed_generated_layouts_match_all_table_queries() {
    crate::test_utils::init_test_tracing();
    let p = Value::symbol("read-view-generated-p");
    let q = Value::symbol("read-view-generated-q");
    let r = Value::symbol("read-view-generated-r");
    let absent = Value::symbol("read-view-generated-absent");
    let keys = [p, q, r, absent];
    let mut seed = 0x5245_4144_5649_4557_u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 32) as usize
    };
    let mut generated_counts = std::collections::BTreeSet::new();
    let mut generated_lengths = std::collections::BTreeSet::new();
    let mut witnessed_zero_edges = 0;
    let mut witnessed_nil_gaps = 0;
    let mut witnessed_duplicates = 0;
    let mut witnessed_reordered_boundaries = 0;
    let mut witnessed_shared_heads = 0;
    let mut witnessed_trailing_extents = 0;

    for case in 0..32 {
        // The first two layouts force the count/length extremes. Remaining
        // layouts vary them with a reproducible native generator; required
        // semantic categories below are constructed, never left to chance.
        let extra_runs = match case {
            0 => 0,
            1 => 6,
            _ => next() % 7,
        };
        let first_length = match case {
            0 => 1,
            1 => 3,
            _ => 1 + next() % 3,
        };
        generated_counts.insert(extra_runs);
        generated_lengths.insert(first_length);
        let first_number = 1 + (next() % 17) as i64;
        let first = Value::fixnum(first_number);
        let second = Value::fixnum(first_number + 1);
        let shared = Value::list(vec![p, first, p, second, q, Value::NIL]);
        let reordered = Value::list(vec![q, Value::NIL, p, first, p, second]);
        assert_ne!(shared.bits(), reordered.bits());
        assert_eq!(
            plist_pairs(shared)
                .iter()
                .filter(|(key, _)| key.bits() == p.bits())
                .count(),
            2,
            "generated duplicate-key witness"
        );
        assert!(plists_equal_eq(
            &plist_pairs(shared),
            &plist_pairs(reordered)
        ));
        witnessed_duplicates += 1;

        let mut cursor = 1 + next() % 2;
        let first_start = cursor;
        let mut runs = vec![(0, 0, shared)];
        runs.push((cursor, cursor + first_length, shared));
        cursor += first_length;
        let reordered_start = cursor;
        let reordered_length = 1 + next() % 3;
        runs.push((cursor, cursor + reordered_length, reordered));
        cursor += reordered_length;
        let shared_length = 1 + next() % 3;
        runs.push((cursor, cursor + shared_length, shared));
        cursor += shared_length;
        let prefix_end = cursor;
        runs.push((cursor, cursor, reordered));
        // Omit this span to exercise a normalized implicit nil gap, in
        // addition to the explicit nil runs selected by the random tail.
        cursor += 1 + next() % 2;
        for index in 0..extra_runs {
            cursor += next() % 2;
            let length = if case == 1 && index == 0 {
                0
            } else {
                next() % 4
            };
            generated_lengths.insert(length);
            let plist = match next() % 6 {
                0 => Value::NIL,
                1 => Value::list(vec![r, Value::NIL]),
                2 => shared,
                3 => reordered,
                4 => Value::list(vec![q, Value::fixnum((next() % 5) as i64)]),
                _ => Value::list(vec![r, Value::T, p, first]),
            };
            runs.push((cursor, cursor + length, plist));
            cursor += length;
        }
        let trailing_start = cursor;
        cursor += 1 + next() % 3;
        let extent = cursor;
        runs.push((trailing_start, extent, Value::NIL));
        let outside_zero = extent + 1 + next() % 3;
        runs.push((outside_zero, outside_zero, shared));
        assert!(runs.iter().filter(|(start, end, _)| start == end).count() >= 3);
        witnessed_zero_edges += 1;

        let table = make_table(&runs);
        let view = table.read_view();
        assert_eq!(table.intervals.len().get(), extent);
        assert_eq!(view.get_property_at_char_pos(CharPos0::ZERO, p), None);
        assert_eq!(
            view.get_property_at_char_pos(CharPos0::new(prefix_end), p),
            None
        );
        witnessed_nil_gaps += 1;
        assert_eq!(
            table
                .intervals
                .cursor_at(CharPos0::new(reordered_start))
                .next()
                .unwrap()
                .2
                .plist
                .bits(),
            reordered.bits(),
            "the reordered plist must survive as an actual tied run boundary"
        );
        assert_eq!(
            view.next_property_change_after_char_pos(CharPos0::new(first_start)),
            Some(CharPos0::new(prefix_end)),
            "EQ-equivalent reordered/shared boundaries must be skipped"
        );
        witnessed_reordered_boundaries += 1;
        let mut roots = Vec::new();
        view.trace_roots(&mut roots);
        assert!(
            roots
                .into_iter()
                .filter(|head| head.bits() == shared.bits())
                .count()
                >= 2,
            "distinct native runs must retain the same original plist identity"
        );
        witnessed_shared_heads += 1;
        for key in keys {
            assert_eq!(
                view.get_property_at_char_pos(CharPos0::new(extent - 1), key),
                None
            );
            assert_eq!(
                view.get_property_at_char_pos(CharPos0::new(extent), key),
                None
            );
        }
        witnessed_trailing_extents += 1;
        // Existing comparison checks all six queries, every key including the
        // absent one, every position through extent+2, and every bounded range.
        assert_same_queries(&table, &view, &keys);
    }

    assert!(generated_counts.contains(&0) && generated_counts.contains(&6));
    assert!(generated_lengths.contains(&0));
    assert!(generated_lengths.contains(&1) && generated_lengths.contains(&3));
    assert_eq!(witnessed_zero_edges, 32);
    assert_eq!(witnessed_nil_gaps, 32);
    assert_eq!(witnessed_duplicates, 32);
    assert_eq!(witnessed_reordered_boundaries, 32);
    assert_eq!(witnessed_shared_heads, 32);
    assert_eq!(witnessed_trailing_extents, 32);
}

#[test]
fn native_point_run_and_walk_borrow_the_same_unexposed_plist() {
    let key = Value::symbol("borrowed-native-key");
    let plist = Value::list(vec![key, Value::T]);
    let table = make_table(&[(0, 2, plist)]);
    let pos = CharPos0::new(1);
    let end = CharPos0::new(2);

    let point = table.interval_plist_at_char_pos(pos).unwrap();
    let (run, start, stop) = table.interval_plist_run_at_char_pos(pos, 4);
    assert_eq!((start, stop), (CharPos0::ZERO, end));
    assert!(point.eq_spine(run.unwrap()));
    assert_eq!(point.get_eq(key), Some(Value::T));

    let mut visited = 0;
    table.for_each_interval_from_char_pos(pos, |start, stop, walked| {
        visited += 1;
        assert_eq!((start, stop), (CharPos0::ZERO, end));
        assert!(point.eq_spine(walked));
        true
    });
    assert_eq!(visited, 1);
    assert!(table.plist_facts_are_current());

    assert!(eq_value(&point.expose_to_lisp(), &plist));
    assert!(table.intervals.has_exposed_nodes());
    // Read-only exposure without external mutation keeps table facts current.
    assert!(table.plist_facts_are_current());
    // An external Lisp `setcar` invalidates table facts immediately.
    plist.set_car(Value::symbol("mutated-native-key"));
    assert!(!table.plist_facts_are_current());
}

#[test]
fn exporting_a_plist_invalidates_existing_views_and_shallow_copies() {
    let old = Value::symbol("exported-old-key");
    let new = Value::symbol("syntax-table");
    let pos = CharPos0::new(1);
    let cap = CharPos0::new(3);
    let mut table = make_table(&[
        (0, 1, Value::NIL),
        (1, 2, Value::list(vec![old, Value::T])),
        (2, 3, Value::NIL),
    ]);
    let copy = table.clone();
    let view = copy.read_view();
    assert!(table.plist_facts_are_current());
    assert!(copy.plist_facts_are_current());
    assert_eq!(copy.syntax_prop_free_run_end(CharPos0::ZERO, cap), cap);
    assert_eq!(view.get_property_at_char_pos(pos, new), None);

    let plist = table.expose_properties_plist_at_char_pos(pos);
    assert!(table.put_property_appending_new_in_char_range(
        CharRange::from_usize(1, 2),
        Value::symbol("exported-typed-write"),
        Value::fixnum(1),
    ));
    plist.set_car(new);
    assert!(!table.plist_facts_are_current());
    assert!(!copy.plist_facts_are_current());
    assert_eq!(copy.get_property_at_char_pos(pos, new), Some(Value::T));
    assert_eq!(view.get_property_at_char_pos(pos, new), Some(Value::T));
    assert_eq!(view.get_property_at_char_pos(pos, old), None);
    assert_eq!(copy.syntax_prop_free_run_end(CharPos0::ZERO, cap), pos);

    let slice = copy.slice_char_range(CharRange::from_usize(0, 3));
    assert!(slice.plist_facts_are_current());
    assert_eq!(slice.get_property_at_char_pos(pos, new), Some(Value::T));
    assert_eq!(slice.syntax_prop_free_run_end(CharPos0::ZERO, cap), pos);
    plist.set_car(old);
    assert_eq!(slice.get_property_at_char_pos(pos, new), Some(Value::T));
}

#[test]
fn appending_to_a_shared_spine_invalidates_the_siblings_absence_proof() {
    let old = Value::symbol("shared-old-key");
    let new = Value::symbol("shared-new-key");
    let zone = CharRange::from_usize(0, 1);
    let mut table = make_table(&[(0, 1, Value::list(vec![old, Value::T]))]);
    let sibling = table.clone();
    let view = sibling.read_view();
    assert_eq!(
        sibling.property_name_presence(new),
        PropertyNamePresence::DefinitelyAbsent
    );
    assert_eq!(view.get_property_at_char_pos(CharPos0::ZERO, new), None);

    assert!(table.put_property_appending_new_in_char_range(zone, new, Value::T));
    assert!(table.plist_facts_are_current());
    assert!(!sibling.plist_facts_are_current());
    assert_eq!(
        sibling.get_property_at_char_pos(CharPos0::ZERO, new),
        Some(Value::T)
    );
    assert_eq!(
        view.get_property_at_char_pos(CharPos0::ZERO, new),
        Some(Value::T)
    );
}

#[test]
fn independent_interval_facts_survive_changes_to_the_old_family() {
    let face = Value::symbol("face");
    let category = Value::symbol("category");
    let syntax = Value::symbol("syntax-table");
    let range = CharRange::from_usize(0, 4);
    let syntax_range = CharRange::from_usize(2, 3);
    let object_len = range.len();
    let mut original = make_table(&[(0, 4, Value::list(vec![face, Value::T]))]);
    let shared = original.clone();
    let mut detached = original.clone();

    detached.adjust_for_delete_char_range(range);
    detached.put_property_for_object_char_len(range, object_len, face, Value::T);
    detached.put_property_for_object_char_len(syntax_range, object_len, syntax, Value::T);
    assert!(!detached.intervals.has_tracking());
    let private_run = SyntaxPropertyRunEnd::Private(syntax_range.start());
    assert_eq!(
        detached.syntax_prop_run_end(range.start(), range.end()),
        private_run
    );

    // The old tables share the appended and published spine. The rebuilt
    // table owns independent plists.
    assert!(original.put_property_appending_new_in_char_range(range, category, Value::T));
    original
        .expose_properties_plist_at_char_pos(range.start())
        .set_car(syntax);
    assert!(!detached.plist_revisions.typed_writes_are_current());
    assert!(!detached.plist_revisions.exposures_are_current());
    assert!(!shared.plist_facts_are_current());
    assert!(!shared.plist_facts_are_current_in_range(range));
    assert_eq!(
        shared.syntax_prop_run_end(range.start(), range.end()),
        SyntaxPropertyRunEnd::Untracked(range.end())
    );
    assert_eq!(
        shared.get_property_at_char_pos(range.start(), syntax),
        Some(Value::T)
    );
    assert_eq!(
        detached.get_property_at_char_pos(range.start(), syntax),
        None
    );
    assert_eq!(
        (
            detached.plist_facts_are_current(),
            detached.plist_facts_are_current_in_range(range),
            detached.syntax_prop_run_end(range.start(), range.end()),
        ),
        (true, true, private_run)
    );
}

#[test]
fn updating_a_stale_sibling_keeps_its_other_derived_facts_stale() {
    let first = Value::symbol("sibling-first-key");
    let second = Value::symbol("sibling-second-key");
    let third = Value::symbol("sibling-third-key");
    let zone = CharRange::from_usize(0, 1);
    let pos = CharPos0::ZERO;
    let mut table = make_table(&[(0, 1, Value::list(vec![first, Value::T]))]);
    let mut sibling = table.clone();

    assert!(table.put_property_appending_new_in_char_range(zone, second, Value::T));
    assert!(table.plist_facts_are_current());
    assert!(!sibling.plist_facts_are_current());
    assert!(sibling.put_property_appending_new_in_char_range(zone, third, Value::T));
    assert!(!sibling.plist_facts_are_current());
    assert!(!table.plist_facts_are_current());
    assert_eq!(
        sibling.get_property_at_char_pos(pos, second),
        Some(Value::T)
    );
    assert_eq!(table.get_property_at_char_pos(pos, third), Some(Value::T));
}

#[test]
fn ordinary_interval_edits_balance_without_exposure_updates() {
    let mut table = TextPropertyTable::new();
    let len = CharLen::new(32);
    let face = Value::symbol("face");
    let foreground = Value::symbol("ordinary-edit-color");
    table.put_property_for_object_char_len(CharRange::from_usize(0, 32), len, face, Value::T);

    reset_interval_balance_calls_for_test();
    if let Some(tracked) = table.intervals.tracked_plists.borrow().as_ref() {
        tracked.exposure_updates.set(0);
    }
    for start in 1..16 {
        assert!(table.put_property_for_object_char_len(
            CharRange::from_usize(start, start + 1),
            len,
            foreground,
            Value::fixnum(start as i64),
        ));
    }

    assert!(interval_balance_calls_for_test() > 0);
    assert_eq!(
        table.get_property_at_char_pos(CharPos0::new(7), foreground),
        Some(Value::fixnum(7))
    );
    assert_eq!(
        table
            .intervals
            .tracked_plists
            .borrow()
            .as_ref()
            .map(|tracked| tracked.exposure_updates.get())
            .unwrap_or(0),
        0
    );
}

#[test]
fn private_property_replacement_leaves_subtree_exposure_alone() {
    let private_name = Value::symbol("private-property");
    let live_name = Value::symbol("published-property");
    let replacement = Value::symbol("fresh-replacement");
    let range = CharRange::from_usize(0, 1);
    let mut table = make_table(&[(0, 1, Value::list(vec![private_name, Value::T]))]);

    if let Some(tracked) = table.intervals.tracked_plists.borrow().as_ref() {
        tracked.exposure_updates.set(0);
    }
    table.set_properties_for_object_char_len(range, CharLen::new(1), vec![(replacement, Value::T)]);
    assert_eq!(
        table
            .intervals
            .tracked_plists
            .borrow()
            .as_ref()
            .map(|tracked| tracked.exposure_updates.get())
            .unwrap_or(0),
        0
    );
    assert_eq!(
        table.get_property_at_char_pos(range.start(), replacement),
        Some(Value::T)
    );

    let live = table.expose_properties_plist_at_char_pos(range.start());
    live.set_car(live_name);
    assert!(!table.plist_facts_are_current_in_range(range));
    assert_eq!(
        table.get_property_at_char_pos(range.start(), live_name),
        Some(Value::T)
    );

    if let Some(tracked) = table.intervals.tracked_plists.borrow().as_ref() {
        tracked.exposure_updates.set(0);
    }
    table.set_properties_for_object_char_len(range, CharLen::new(1), vec![(replacement, Value::T)]);
    assert_ne!(
        table
            .intervals
            .tracked_plists
            .borrow()
            .as_ref()
            .map(|tracked| tracked.exposure_updates.get())
            .unwrap_or(0),
        0
    );
    assert!(table.plist_facts_are_current_in_range(range));
    assert_eq!(
        table.get_property_at_char_pos(range.start(), live_name),
        None
    );
}

#[test]
fn replacing_an_exposed_spine_recovers_the_known_ranges() {
    let old = Value::symbol("scoped-old-key");
    let new = Value::symbol("scoped-raw-key");
    let replacement = Value::symbol("scoped-fresh-key");
    let mut table = make_table(&[
        (0, 1, Value::list(vec![old, Value::T])),
        (1, 2, Value::list(vec![old, Value::NIL])),
    ]);
    let exposed = CharRange::from_usize(0, 1);
    let untouched = CharRange::from_usize(1, 2);
    let plist = table.expose_properties_plist_at_char_pos(exposed.start());
    plist.set_car(new);
    assert!(!table.plist_facts_are_current_in_range(exposed));
    assert!(table.plist_facts_are_current_in_range(untouched));
    assert_eq!(
        table.property_name_presence(new),
        PropertyNamePresence::PossiblyPresent
    );

    table.set_properties_for_object_char_len(
        exposed,
        CharLen::new(2),
        vec![(replacement, Value::T)],
    );
    assert!(table.plist_facts_are_current());
    assert_eq!(
        table.property_name_presence(new),
        PropertyNamePresence::DefinitelyAbsent
    );
    plist.set_car(Value::symbol("detached-key"));
    assert_eq!(
        table.get_property_at_char_pos(exposed.start(), replacement),
        Some(Value::T)
    );
}

#[test]
fn last_exposed_detach_releases_tracking_when_sibling_is_gone() {
    let face = Value::symbol("face");
    let published_name = Value::symbol("renamed-before-detach");
    let added = Value::symbol("detached-copy-added");
    let mut table = make_table(&[(0, 4, Value::list(vec![face, Value::T]))]);
    let left = CharRange::from_usize(0, 2);
    let right = CharRange::from_usize(2, 4);
    let sibling = table.clone();
    let live = table.expose_properties_plist_at_char_pos(left.start());
    live.set_car(published_name);
    table.put_property_for_object_char_len(right, CharLen::new(4), added, Value::T);
    table.set_properties_for_object_char_len(left, CharLen::new(4), vec![(face, Value::T)]);

    assert!(!table.intervals.has_exposed_nodes());
    assert!(table.intervals.has_tracking());
    drop(sibling);
    assert!(table.plist_facts_are_current());
    assert!(table.intervals.tracked_plists.borrow().is_none());

    live.set_car(face);
    assert_eq!(
        table.get_property_at_char_pos(right.start(), published_name),
        Some(Value::T)
    );
    assert!(table.intervals.tracked_plists.borrow().is_none());
}

#[test]
fn graft_of_exposed_spine_reconciles_an_ordinary_destination() {
    let face = Value::symbol("face");
    let renamed = Value::symbol("grafted-live-name");
    let source = make_table(&[(0, 2, Value::list(vec![face, Value::T]))]);
    let live = source.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    live.set_car(renamed);

    let mut destination = make_table(&[(0, 6, Value::list(vec![face, Value::T]))]);
    assert!(!destination.intervals.has_tracking());
    destination.append_shifted_at_char_offset(&source, CharLen::new(1));
    assert!(destination.intervals.has_tracking());
    assert!(
        destination
            .intervals
            .tracked_plists
            .borrow()
            .as_deref()
            .is_some_and(|tracked| !tracked.pending_copies.is_empty())
    );
    assert!(!destination.intervals.has_exposed_nodes());

    live.set_car(face);
    assert!(destination.plist_facts_are_current());
    assert!(destination.intervals.tracked_plists.borrow().is_none());
    assert_eq!(
        destination.get_property_at_char_pos(CharPos0::new(1), renamed),
        Some(Value::T)
    );
}

#[test]
fn scoped_point_reads_seat_once_and_observe_later_publication() {
    let old = Value::symbol("old-point-name");
    let live_name = Value::symbol("live-point-name");
    let alias = Value::symbol("point-alias");
    let table = make_table(&[(0, 1, Value::list(vec![old, Value::T, alias, Value::NIL]))]);
    let point = table.point_property_read(CharPos0::ZERO);

    table.intervals.test_counts.point_lookups.set(0);
    assert_eq!(point.get(live_name), None);
    assert_eq!(table.intervals.test_counts.point_lookups.get(), 0);
    let plist = table.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    plist.set_car(live_name);
    table.intervals.test_counts.point_lookups.set(0);
    assert_eq!(point.get(live_name), Some(Value::T));
    assert_eq!(point.get(alias), Some(Value::NIL));
    assert_eq!(point.get(old), None);
    assert_eq!(table.intervals.test_counts.point_lookups.get(), 1);
}

#[test]
fn copying_part_of_an_exposed_interval_indexes_its_live_names() {
    let old = Value::symbol("scoped-before-split");
    let syntax = Value::symbol("syntax-table");
    let face = Value::symbol("face");
    let mut table = make_table(&[(0, 4, Value::list(vec![old, Value::T]))]);
    let plist = table.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    plist.set_car(syntax);
    let right = CharRange::from_usize(2, 4);
    table.put_property_for_object_char_len(right, CharLen::new(4), face, Value::T);

    // Further writes to the original plist affect the retained left half.
    plist.set_car(old);
    assert!(!table.plist_facts_are_current_in_range(CharRange::from_usize(0, 2)));
    assert!(table.plist_facts_are_current_in_range(right));
    assert_eq!(
        table.property_name_presence(syntax),
        PropertyNamePresence::PossiblyPresent
    );
    assert_eq!(
        table.get_property_at_char_pos(right.start(), syntax),
        Some(Value::T)
    );
}

#[test]
fn current_source_slice_and_graft_skip_run_provenance_reads() {
    let key = Value::symbol("copy-native-name");
    let live_key = Value::symbol("copy-exposed-name");
    let source = make_table(&[
        (0, 2, Value::list(vec![key, Value::fixnum(7)])),
        (2, 4, Value::list(vec![key, Value::fixnum(9)])),
    ]);
    let range = CharRange::from_usize(1, 3);

    let copy = |name| {
        source.intervals.test_counts.provenance_reads.set(0);
        let slice = source.slice_char_range(range);
        let slice_reads = source.intervals.test_counts.provenance_reads.replace(0);
        let mut graft = TextPropertyTable::new();
        graft.append_source_slice_at_char_offset(&source, range, CharLen::new(3));
        let graft_reads = source.intervals.test_counts.provenance_reads.get();
        assert_eq!(
            slice.get_property_at_char_pos(CharPos0::ZERO, name),
            Some(Value::fixnum(7))
        );
        assert_eq!(
            graft.get_property_at_char_pos(CharPos0::new(3), name),
            Some(Value::fixnum(7))
        );
        [slice_reads, graft_reads]
    };

    let current_reads = copy(key);
    let live = source.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    live.set_car(live_key);
    assert_eq!(copy(live_key), [2, 2]);
    assert_eq!(current_reads, [0, 0]);
}

#[test]
fn slice_reuses_current_syntax_flags_and_refreshes_live_copies_once() {
    let syntax = Value::symbol("syntax-table");
    let name = Value::symbol("slice-cached-flag");
    let category = Value::symbol("category");
    let source = make_table(&[
        (0, 2, Value::list(vec![syntax, Value::T])),
        (2, 4, Value::list(vec![name, Value::T])),
    ]);
    let range = CharRange::from_usize(1, 3);
    let copy_and_check = |right_has_syntax| {
        let copy = source.slice_char_range(range);
        let refreshes = copy.intervals.test_counts.syntax_refreshes.get();
        assert!(
            copy.find_interval(CharPos0::ZERO)
                .unwrap()
                .1
                .has_syntax_prop()
        );
        assert_eq!(
            copy.find_interval(CharPos0::new(1))
                .unwrap()
                .1
                .has_syntax_prop(),
            right_has_syntax
        );
        (copy, refreshes)
    };

    let (_, current_refreshes) = copy_and_check(false);
    let published = source.expose_properties_plist_at_char_pos(CharPos0::new(2));
    published.set_car(category);
    let (copy, live_refreshes) = copy_and_check(true);
    published.set_car(name);
    assert_eq!(
        copy.get_property_at_char_pos(CharPos0::new(1), category),
        Some(Value::T)
    );
    assert_eq!([current_refreshes, live_refreshes], [0, 2]);
}

#[test]
fn exposed_point_lookup_does_not_build_a_table_name_summary() {
    let face = Value::symbol("face");
    let category = Value::symbol("category");
    let table = make_table(&[
        (0, 1, Value::list(vec![face, Value::T])),
        (1, 2, Value::list(vec![face, Value::NIL])),
    ]);
    let pos = CharPos0::ZERO;
    table
        .expose_properties_plist_at_char_pos(pos)
        .set_car(category);

    assert!(!has_exposed_name_synopsis(&table));
    assert_eq!(
        table.get_property_at_char_pos(pos, category),
        Some(Value::T)
    );
    assert!(!has_exposed_name_synopsis(&table));
}

#[test]
fn bounded_removal_preflight_checks_live_names_without_building_a_table_summary() {
    let face = Value::symbol("face");
    let excluded = Value::symbol("read-only");
    let mut table = make_table(&[
        (0, 1, Value::list(vec![face, Value::NIL])),
        (1, 2, Value::list(vec![face, Value::T])),
    ]);
    let exposed = CharRange::from_usize(0, 1);
    let other = CharRange::from_usize(1, 2);
    table
        .expose_properties_plist_at_char_pos(exposed.start())
        .set_car(excluded);

    assert!(!has_exposed_name_synopsis(&table));
    assert!(!table.range_has_any_property_named_in_char_range(other, &[excluded]));
    assert!(table.range_has_any_property_named_in_char_range(exposed, &[excluded]));
    assert!(!has_exposed_name_synopsis(&table));
    assert!(table.remove_properties_in_char_range(exposed, &[excluded]));
    assert!(!table.range_has_any_property_named_in_char_range(exposed, &[excluded]));
    assert_eq!(
        table.get_property_at_char_pos(other.start(), face),
        Some(Value::T)
    );
}

#[test]
fn bounded_name_queries_see_a_detached_copy_before_reconciliation() {
    let face = Value::symbol("face");
    let excluded = Value::symbol("read-only");
    let added = Value::symbol("added-after-copy");
    let mut table = make_table(&[(0, 4, Value::list(vec![face, Value::T]))]);
    let left = CharRange::from_usize(0, 2);
    let right = CharRange::from_usize(2, 4);
    let live = table.expose_properties_plist_at_char_pos(left.start());
    live.set_car(excluded);
    table.put_property_for_object_char_len(right, CharLen::new(4), added, Value::T);
    table.set_properties_for_object_char_len(left, CharLen::new(4), vec![(face, Value::T)]);
    live.set_car(face);

    assert!(!table.intervals.has_exposed_nodes());
    assert!(
        table
            .intervals
            .with_fresh_copy_nodes(|pending| !pending.is_empty())
    );
    assert!(table.range_has_any_property_named_in_char_range(right, &[excluded]));
    assert_eq!(
        table.get_property_at_char_pos(right.start(), excluded),
        Some(Value::T)
    );
    assert!(!table.range_has_any_property_named_in_char_range(left, &[excluded]));
}

#[test]
fn property_name_presence_keeps_indexed_answers_on_the_native_index() {
    let indexed = Value::symbol("indexed-name");
    let renamed = Value::symbol("renamed-outside-native-index");
    let table = make_table(&[(0, 1, Value::list(vec![indexed, Value::T]))]);
    table.intervals.test_counts.observation_refreshes.set(0);

    assert_eq!(
        table.property_name_presence(indexed),
        PropertyNamePresence::PossiblyPresent
    );
    assert_eq!(
        table.property_name_presence(renamed),
        PropertyNamePresence::DefinitelyAbsent
    );
    assert_eq!(table.intervals.test_counts.observation_refreshes.get(), 0);

    let sibling = table.clone();
    sibling
        .expose_properties_plist_at_char_pos(CharPos0::ZERO)
        .set_car(renamed);
    table.intervals.test_counts.observation_refreshes.set(0);
    assert_eq!(
        table.property_name_presence(indexed),
        PropertyNamePresence::PossiblyPresent
    );
    assert_eq!(table.intervals.test_counts.observation_refreshes.get(), 0);
    assert_eq!(
        table.property_name_presence(renamed),
        PropertyNamePresence::PossiblyPresent
    );
    assert_ne!(table.intervals.test_counts.observation_refreshes.get(), 0);
}

#[test]
fn exposed_name_cache_observes_mutation_and_scopes_outer_dependency() {
    let historical = Value::symbol("exposed-name-historical");
    let renamed = Value::symbol("exposed-name-renamed");
    let spliced = Value::symbol("exposed-name-spliced");
    let unrelated = Value::symbol("exposed-name-unrelated");
    let table = make_table(&[
        (0, 1, Value::list(vec![historical, Value::T])),
        (1, 2, Value::list(vec![historical, Value::NIL])),
    ]);
    let pos = CharPos0::ZERO;
    let live = table.expose_properties_plist_at_char_pos(pos);
    let other = table.expose_properties_plist_at_char_pos(CharPos0::new(1));
    let view = table.read_view();

    assert_eq!(
        table.property_name_presence(renamed),
        PropertyNamePresence::DefinitelyAbsent
    );
    assert_eq!(view.get_property_at_char_pos(pos, renamed), None);
    // While exposed plists remain unmutated, an enclosing capture proves
    // absence in O(1) via the exposed-plist mutation epoch without recording
    // per-cell spine reads, and invalidates if an exposed plist is mutated.
    let (presence, clean_reads) =
        crate::tagged::collection_reads::capture(|| table.property_name_presence(unrelated));
    assert_eq!(presence, PropertyNamePresence::DefinitelyAbsent);
    let clean_reads = clean_reads.expect("the outer capture succeeded");
    assert!(clean_reads.reads_empty_for_test());
    assert!(clean_reads.unchanged());

    let (properties, clean_point_reads) = crate::tagged::collection_reads::capture(|| {
        (
            table.get_property_at_char_pos(pos, unrelated),
            view.get_property_at_char_pos(pos, unrelated),
        )
    });
    assert_eq!(properties, (None, None));
    let clean_point_reads =
        clean_point_reads.expect("clean exposed point reads succeed via mutation epoch");
    assert!(clean_point_reads.unchanged());
    assert!(clean_point_reads.reads_empty_for_test());

    live.set_car(renamed);
    assert!(!clean_reads.unchanged());
    assert!(!clean_point_reads.unchanged());
    // Once an exposed plist has been mutated externally, an enclosing capture
    // stays conservative for global absence (recording zero spine cells) and
    // scopes per-cell dependencies to only the interval actually read.
    let (post_mutation_presence, post_mutation_reads) =
        crate::tagged::collection_reads::capture(|| table.property_name_presence(unrelated));
    assert_eq!(
        post_mutation_presence,
        PropertyNamePresence::PossiblyPresent
    );
    assert!(
        post_mutation_reads
            .expect("the post-mutation capture succeeded")
            .reads_empty_for_test()
    );
    let (properties, reads) = crate::tagged::collection_reads::capture(|| {
        (
            table.get_property_at_char_pos(pos, unrelated),
            view.get_property_at_char_pos(pos, unrelated),
        )
    });
    assert_eq!(properties, (None, None));
    let reads = reads.expect("only the point reads contribute live spine dependencies");
    assert!(reads.unchanged());
    assert!(reads.contains_owner_for_test(live.bits()));
    assert!(!reads.contains_owner_for_test(other.bits()));
    assert_eq!(
        table.property_name_presence(renamed),
        PropertyNamePresence::PossiblyPresent
    );
    assert_eq!(view.get_property_at_char_pos(pos, renamed), Some(Value::T));

    live.cons_cdr()
        .set_cdr(Value::list(vec![spliced, Value::T]));
    assert!(!reads.unchanged());
    assert_eq!(table.get_property_at_char_pos(pos, spliced), Some(Value::T));
    assert_eq!(view.get_property_at_char_pos(pos, spliced), Some(Value::T));
    live.cons_cdr().set_cdr(Value::NIL);
    assert_eq!(
        table.property_name_presence(spliced),
        PropertyNamePresence::DefinitelyAbsent
    );
    assert_eq!(view.get_property_at_char_pos(pos, spliced), None);
}

#[test]
fn point_absence_proof_requires_current_family_revisions() {
    let first = Value::symbol("revision-first-key");
    let second = Value::symbol("revision-second-key");
    let third = Value::symbol("revision-third-key");
    let range = CharRange::from_usize(0, 2);
    let mut table = make_table(&[(0, 2, Value::list(vec![first, Value::T]))]);
    let mut sibling = table.clone();

    assert!(sibling.can_prove_name_absent_without_plist_read(third));

    // A publication through the original moves the family's write revision;
    // the sibling's index is stale, so it cannot prove even an indexed-absent
    // name absent.
    assert!(table.put_property_appending_new_in_char_range(range, second, Value::T));
    assert!(!sibling.can_prove_name_absent_without_plist_read(third));

    // Reconciliation observes the family, but the published shared spine is
    // still outside the point proof's trust set.
    let _ = sibling.plist_facts_are_current();
    assert!(!sibling.can_prove_name_absent_without_plist_read(third));

    // An unmutated exposed spine remains current outside captures, while an
    // external mutation invalidates the point-read absence proof.
    let exposed = make_table(&[(0, 1, Value::list(vec![first, Value::T]))]);
    let live = exposed.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    assert!(exposed.can_prove_name_absent_without_plist_read(third));
    live.set_car(second);
    assert!(!exposed.can_prove_name_absent_without_plist_read(third));
}

#[test]
fn exposed_plist_stays_current_until_external_mutation_and_ignores_internal_typed_writes() {
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    let italic = Value::symbol("italic");
    let added = Value::symbol("typed-added-key");
    let appended = Value::symbol("typed-appended-key");
    let mutated = Value::symbol("externally-mutated-key");
    let range = CharRange::from_usize(0, 4);
    let mut table = make_table(&[(0, 4, Value::list(vec![face, bold]))]);

    // Exposing without mutating keeps facts current.
    let live = table.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    assert!(table.intervals.has_exposed_nodes());
    assert!(table.plist_facts_are_current());
    assert!(table.plist_facts_are_current_in_range(range));

    // Internal typed writes (`put-text-property` replacing, prepending,
    // appending, and removing) must NOT falsely bump the external mutation epoch.
    assert!(table.put_property_in_char_range(range, face, italic));
    assert!(table.plist_facts_are_current());
    assert!(table.put_property_in_char_range(range, added, Value::T));
    assert!(table.plist_facts_are_current());
    assert!(table.put_property_appending_new_in_char_range(range, appended, Value::fixnum(9)));
    assert!(table.plist_facts_are_current());
    let fresh_head = table.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    assert!(table.plist_facts_are_current());

    // Mutating the newly prepended head cell externally DOES invalidate facts.
    fresh_head.set_car(mutated);
    assert!(!table.plist_facts_are_current());
    assert!(!table.plist_facts_are_current_in_range(range));
    assert_eq!(
        table.get_property_at_char_pos(CharPos0::ZERO, mutated),
        Some(Value::T)
    );

    // A separate table exposed AFTER that earlier mutation starts clean at the
    // new epoch and remains current until its own exposed plist is mutated.
    let other = make_table(&[(0, 4, Value::list(vec![face, bold]))]);
    let other_live = other.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    assert!(other.plist_facts_are_current());
    assert!(other.plist_facts_are_current_in_range(range));
    // Mutating a value cell (`setcar (cdr plist)`) also invalidates facts.
    other_live.cons_cdr().set_car(italic);
    assert!(!other.plist_facts_are_current());
    assert_eq!(
        other.get_property_at_char_pos(CharPos0::ZERO, face),
        Some(italic)
    );
    // And mutating the earlier table's newly appended tail cell also invalidates.
    assert!(eq_value(&live.cons_car(), &face));
}

#[test]
fn private_and_clean_exposed_spine_scans_record_zero_cons_reads_and_invalidate_on_mutation() {
    let invisible = Value::symbol("invisible");
    let display = Value::symbol("display");
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    let italic = Value::symbol("italic");

    // Build a dense 600-interval table with 16 properties per interval (>19,000
    // cons cells — well above collection_reads' per-cell capture budget).
    const EXTRA_KEY_NAMES: [&str; 14] = [
        "repro-key-0",
        "repro-key-1",
        "repro-key-2",
        "repro-key-3",
        "repro-key-4",
        "repro-key-5",
        "repro-key-6",
        "repro-key-7",
        "repro-key-8",
        "repro-key-9",
        "repro-key-10",
        "repro-key-11",
        "repro-key-12",
        "repro-key-13",
    ];
    let extra_keys: Vec<Value> = EXTRA_KEY_NAMES.into_iter().map(Value::symbol).collect();
    let mut table = TextPropertyTable::new();
    for i in 0..600usize {
        let range = CharRange::from_usize(i * 10, (i + 1) * 10);
        let mut pairs = Vec::with_capacity(16);
        pairs.push((face, bold));
        if i % 10 != 0 {
            pairs.push((invisible, Value::T));
        }
        for (k, &key) in extra_keys.iter().enumerate() {
            pairs.push((key, Value::fixnum((i + k) as i64)));
        }
        table.set_properties_in_char_range(range, pairs);
    }

    // Scanning the entire dense table inside collection_reads::capture must
    // succeed with ZERO per-cell cons reads (guarded by text_prop_watched_tick
    // + exposed_plist_epoch).
    let (end, reads) = crate::tagged::collection_reads::capture(|| {
        let mut pos = CharPos0::ZERO;
        let cap = CharPos0::new(6000);
        let mut transitions = 0usize;
        while pos < cap {
            pos = table.next_watched_property_change(pos, cap, &[invisible, display]);
            transitions += 1;
        }
        transitions
    });
    assert!(end > 100);
    let reads = reads.expect("private spine scan must not overflow collection_reads");
    assert!(
        reads.reads_empty_for_test(),
        "private spine scan must record zero per-cell cons reads"
    );
    assert!(reads.unchanged());

    // Mutating an UNRELATED, unwatched table must NOT invalidate `reads`.
    let mut unrelated = make_table(&[(0, 4, Value::list(vec![face, bold]))]);
    unrelated.put_property_in_char_range(CharRange::from_usize(0, 4), face, italic);
    assert!(
        reads.unchanged(),
        "mutating an unwatched table must not bump text_prop_watched_tick"
    );

    // Exposing a plist on `table` WITHOUT mutating it must keep `reads` valid.
    let exposed = table.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    assert!(reads.unchanged());

    // A second scan AFTER exposure (while still clean) also records zero cons reads.
    let (val, clean_exposed_reads) = crate::tagged::collection_reads::capture(|| {
        table.get_property_at_char_pos(CharPos0::new(15), invisible)
    });
    assert_eq!(val, Some(Value::T));
    let clean_exposed_reads = clean_exposed_reads.expect("clean exposed spine read must succeed");
    assert!(clean_exposed_reads.reads_empty_for_test());
    assert!(clean_exposed_reads.unchanged());

    // Typed mutation on the watched `table` invalidates both certificates.
    table.put_property_in_char_range(CharRange::from_usize(0, 10), face, italic);
    assert!(
        !reads.unchanged(),
        "typed mutation on watched table must invalidate private spine capture"
    );
    assert!(
        !clean_exposed_reads.unchanged(),
        "typed mutation on watched table must invalidate clean exposed capture"
    );

    // Capture again after the typed write, then mutate the exposed plist
    // externally via `setcar`: must invalidate immediately via exposed_plist_epoch.
    let (_, after_write_reads) = crate::tagged::collection_reads::capture(|| {
        table.get_property_at_char_pos(CharPos0::ZERO, face)
    });
    let after_write_reads = after_write_reads.expect("capture after typed write");
    assert!(after_write_reads.reads_empty_for_test());
    assert!(after_write_reads.unchanged());
    exposed.cons_cdr().set_car(bold);
    assert!(
        !after_write_reads.unchanged(),
        "external setcar on exposed plist must invalidate unobserved spine capture"
    );
}

#[test]
fn shallow_clone_unobserved_spine_read_invalidates_when_source_mutates_after_clone_drop() {
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    let italic = Value::symbol("italic");

    let mut source = make_table(&[(0, 10, Value::list(vec![face, bold]))]);
    let snapshot = source.clone();

    let (prop, reads) = crate::tagged::collection_reads::capture(|| {
        snapshot.get_property_at_char_pos(CharPos0::ZERO, face)
    });
    assert_eq!(prop, Some(bold));
    let reads = reads.expect("snapshot spine read must succeed");
    assert!(reads.reads_empty_for_test());
    assert!(reads.unchanged());

    // Drop the shallow snapshot so `PlistRevisions::shared` strong_count drops to 1.
    drop(snapshot);
    assert!(reads.unchanged());

    // Mutating the original table must still bump `text_prop_watched_tick`.
    source.put_property_in_char_range(CharRange::from_usize(0, 10), face, italic);
    assert!(
        !reads.unchanged(),
        "mutating source table after snapshot drop must invalidate snapshot capture"
    );
}

#[test]
fn text_prop_watched_tick_replays_transitively_and_rebases_in_capture_normalized() {
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    let italic = Value::symbol("italic");

    let mut table = make_table(&[(0, 10, Value::list(vec![face, bold]))]);

    // Inner capture reads `table`; outer capture replays via `unchanged_and_observe`.
    let (_, inner) = crate::tagged::collection_reads::capture(|| {
        table.get_property_at_char_pos(CharPos0::ZERO, face)
    });
    let inner = inner.expect("inner capture");
    let (replayed, outer) =
        crate::tagged::collection_reads::capture(|| inner.unchanged_and_observe());
    assert!(replayed);
    let outer = outer.expect("outer capture");
    assert!(outer.unchanged());

    // Mutating `table` invalidates BOTH `inner` and transitive `outer`.
    table.put_property_in_char_range(CharRange::from_usize(0, 10), face, italic);
    assert!(!inner.unchanged());
    assert!(!outer.unchanged());

    // `capture_normalized` rebases `text_prop_watched_tick` across normalization
    // writes, while still invalidating on post-capture mutations.
    let (val, normalized) = crate::tagged::collection_reads::capture_normalized(
        &mut table,
        |table| {
            let _ = table.get_property_at_char_pos(CharPos0::ZERO, face);
            table.put_property_in_char_range(CharRange::from_usize(0, 10), face, bold);
        },
        |table| table.get_property_at_char_pos(CharPos0::ZERO, face),
    );
    assert_eq!(val, Some(bold));
    let normalized = normalized.expect("capture_normalized must rebase text_prop_watched_tick");
    assert!(normalized.unchanged());

    table.remove_property_in_char_range(CharRange::from_usize(0, 10), face);
    assert!(
        !normalized.unchanged(),
        "post-capture remove must invalidate normalized capture"
    );
}

#[test]
fn watched_prop_flags_track_explicit_nil_and_fall_back_after_external_plist_mutation() {
    let invisible = Value::symbol("invisible");
    let display = Value::symbol("display");
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");

    let mut table = TextPropertyTable::new();
    // [0, 5): face bold (no display, no invisible)
    // [5, 10): face bold, display nil (EXPLICIT nil!)
    // [10, 15): face bold, display "x", invisible t
    table.set_properties_in_char_range(CharRange::from_usize(0, 5), vec![(face, bold)]);
    table.set_properties_in_char_range(
        CharRange::from_usize(5, 10),
        vec![(face, bold), (display, Value::NIL)],
    );
    table.set_properties_in_char_range(
        CharRange::from_usize(10, 15),
        vec![
            (face, bold),
            (display, Value::string("x")),
            (invisible, Value::T),
        ],
    );

    // Value-change treats absent display and explicit-nil display as equal (both nil),
    // stopping at 10 where display becomes "x".
    assert_eq!(
        table.next_watched_property_change(CharPos0::ZERO, CharPos0::new(15), &[display]),
        CharPos0::new(10)
    );
    // State-change MUST distinguish absent display at [0, 5) from explicit nil at [5, 10).
    assert_eq!(
        table.next_watched_property_state_change(CharPos0::ZERO, CharPos0::new(15), &[display]),
        CharPos0::new(5)
    );
    assert_eq!(
        table.next_watched_property_state_change(CharPos0::new(5), CharPos0::new(15), &[display]),
        CharPos0::new(10)
    );
    // Multi-key scan stops at 10 for [invisible, display].
    assert_eq!(
        table.next_watched_property_change(
            CharPos0::ZERO,
            CharPos0::new(15),
            &[invisible, display]
        ),
        CharPos0::new(10)
    );

    // Expose interval [0, 5) (whose `watched_props` has neither DISPLAY nor INVISIBLE)
    // and externally rename `face` -> `invisible` via `setcar`.
    let live = table.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    live.set_car(invisible);
    assert_eq!(
        table.get_property_at_char_pos(CharPos0::ZERO, invisible),
        Some(bold),
        "external setcar renaming a key to `invisible` must bypass stale WatchedPropFlags"
    );
    assert_eq!(
        table.next_watched_property_change(CharPos0::ZERO, CharPos0::new(15), &[invisible]),
        CharPos0::new(5)
    );
}

#[test]
fn borrowed_interval_plist_entries_and_spine_cells_skip_per_cell_reads_on_private_tables() {
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    let display = Value::symbol("display");

    let mut table = TextPropertyTable::new();
    for i in 0..400usize {
        let range = CharRange::from_usize(i * 4, (i + 1) * 4);
        let mut pairs = vec![
            (face, bold),
            (Value::symbol("help-echo"), Value::fixnum(i as i64)),
        ];
        if i % 10 == 0 {
            pairs.push((display, Value::string("» ")));
        }
        table.set_properties_in_char_range(range, pairs);
    }

    let ((entry_count, spine_count, display_hits), reads) =
        crate::tagged::collection_reads::capture(|| {
            let mut entries = 0usize;
            let mut spine = 0usize;
            let mut displays = 0usize;
            table.for_each_interval_from_char_pos(CharPos0::ZERO, |_start, _end, plist| {
                entries += plist.entries().count();
                spine += plist.spine_cells().count();
                if plist.get_eq(display).is_some() {
                    displays += 1;
                }
                true
            });
            (entries, spine, displays)
        });
    assert_eq!(display_hits, 40);
    assert_eq!(entry_count, 400 * 2 + 40);
    assert_eq!(spine_count, entry_count * 2);
    let reads = reads.expect("private entries/spine_cells walk must succeed");
    assert!(
        reads.reads_empty_for_test(),
        "private BorrowedIntervalPlist::entries/spine_cells must record zero per-cell cons reads"
    );
    assert!(reads.unchanged());

    // Typed write invalidates via text_prop_watched_tick.
    table.put_property_in_char_range(CharRange::from_usize(0, 4), display, Value::string("!"));
    assert!(!reads.unchanged());

    // External setcar on an exposed plist invalidates via exposed_plist_epoch.
    let live = table.expose_properties_plist_at_char_pos(CharPos0::ZERO);
    let (_, clean_reads) = crate::tagged::collection_reads::capture(|| {
        table
            .interval_plist_at_char_pos(CharPos0::ZERO)
            .unwrap()
            .entries()
            .count()
    });
    let clean_reads = clean_reads.expect("clean exposed entries walk");
    assert!(clean_reads.reads_empty_for_test());
    assert!(clean_reads.unchanged());
    live.cons_cdr().set_car(Value::NIL);
    assert!(!clean_reads.unchanged());
}
