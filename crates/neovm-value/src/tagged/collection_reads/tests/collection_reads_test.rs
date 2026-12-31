use super::*;
use crate::value::Value;

#[test]
fn repeated_reads_skip_capture_state_but_preserve_nested_dependencies() {
    let source = Value::cons(Value::NIL, Value::NIL);
    let (_, outer) = capture(|| {
        OBSERVATION_STATE_ACCESSES.with(|count| count.set(0));
        for _ in 0..1024 {
            source.cons_car();
        }
        assert_eq!(OBSERVATION_STATE_ACCESSES.with(Cell::get), 1);
        let (_, inner) = capture(|| {
            for _ in 0..1024 {
                source.cons_cdr();
            }
        });
        assert_eq!(OBSERVATION_STATE_ACCESSES.with(Cell::get), 2);
        source.set_car(Value::T);
        assert!(!inner.unwrap().unchanged());
        source.cons_car();
        assert_eq!(OBSERVATION_STATE_ACCESSES.with(Cell::get), 3);
    });
    assert!(
        outer.is_none(),
        "the first read must still precede the mutation"
    );
}

#[test]
fn observed_cons_survives_unrelated_mutation_but_not_its_own() {
    let source = Value::list(vec![Value::fixnum(1), Value::fixnum(2)]);
    let unrelated = Value::cons(Value::NIL, Value::NIL);
    let (_, reads) = capture(|| source.cons_cdr().cons_car());
    let reads = reads.unwrap();
    unrelated.set_cdr(Value::T);
    assert!(reads.unchanged());
    source.cons_cdr().set_car(Value::fixnum(3));
    assert!(!reads.unchanged());
}

#[test]
fn live_plist_journal_checks_unrelated_and_relevant_writes() {
    let spine = Value::cons(Value::NIL, Value::NIL);
    let other = Value::cons(Value::NIL, Value::NIL);
    let (_, journal) = capture_live_plist(|| spine.cons_car());
    let mut journal = journal.expect("a live cons read can be stamped");
    other.set_car(Value::T);
    assert!(journal.is_current());
    spine.set_car(Value::T);
    assert!(!journal.is_current());
}

#[test]
fn nested_capture_and_write_during_observation_are_conservative() {
    let source = Value::cons(Value::NIL, Value::NIL);
    let (_, outer) = capture(|| {
        let (_, inner) = capture(|| source.cons_car());
        assert!(inner.unwrap().unchanged());
    });
    let outer = outer.unwrap();
    source.set_car(Value::T);
    assert!(!outer.unchanged());
    let (_, invalid) = capture(|| {
        source.cons_car();
        source.set_car(Value::NIL);
    });
    assert!(invalid.is_none());
    let (_, fresh) = capture(|| {
        source.set_car(Value::T);
        source.cons_car()
    });
    assert!(fresh.unwrap().unchanged());
}

#[test]
fn nested_cache_hit_propagates_dependencies() {
    let source = Value::cons(Value::NIL, Value::NIL);
    let (_, inner) = capture(|| source.cons_car());
    let inner = inner.unwrap();
    let (_, outer) = capture(|| assert!(inner.unchanged_and_observe()));
    source.set_car(Value::T);
    assert!(!outer.unwrap().unchanged());
}

#[test]
fn normalization_retains_dependencies_without_rebasing_outer_reads() {
    let mut source = Value::cons(Value::NIL, Value::NIL);
    let (_, outer) = capture(|| {
        source.cons_car();
        let (result, inner) = capture_normalized(
            &mut source,
            |source| {
                source.cons_car();
                source.set_car(Value::T);
            },
            |source| source.cons_car(),
        );
        assert_eq!(result, Value::T);
        assert!(inner.unwrap().unchanged());
    });
    assert!(outer.is_none());
    let (_, reads) = capture_normalized(
        &mut source,
        |source| {
            source.cons_car();
            source.set_car(Value::NIL);
        },
        |_| (),
    );
    source.set_car(Value::T);
    assert!(!reads.unwrap().unchanged());
}

#[test]
fn nested_scope_budget_is_bounded_and_recovers() {
    fn nested(depth: usize) {
        let (_, reads) = capture(|| {
            assert!(with_state(|s| s.borrow().captures.len()) <= MAX_DEPTH);
            if depth > 0 {
                nested(depth - 1);
            }
        });
        assert!(reads.is_none());
    }
    nested(MAX_DEPTH + 5);
    assert_eq!(ACTIVE.with(Cell::get), ActiveFlag::Inactive);
    assert!(capture(|| ()).1.unwrap().unchanged());
}

#[test]
fn vector_string_and_character_table_mutations_invalidate_reads() {
    let vector = Value::vector(vec![Value::NIL]);
    let string = Value::string("abc");
    let table = Value::make_char_table(Value::NIL, Value::NIL, 0);
    let (_, reads) = capture(|| vector.as_vector_data().unwrap().len());
    vector.set_vector_slot(0, Value::T);
    assert!(!reads.unwrap().unchanged());
    let (_, reads) = capture(|| string.as_str_owned());
    string.set_string_byte_same_char_count(0, b'z');
    assert!(!reads.unwrap().unchanged());
    let (_, reads) = capture(|| table.as_char_table_obj().unwrap().defalt.get());
    table.with_char_table_mut(|table| table.set_default(Value::T));
    assert!(!reads.unwrap().unchanged());
}

#[test]
fn lost_mutation_history_refuses_reuse() {
    let source = Value::cons(Value::NIL, Value::NIL);
    let unrelated = Value::cons(Value::NIL, Value::NIL);
    let (_, reads) = capture(|| source.cons_car());
    let reads = reads.unwrap();
    for _ in 0..=JOURNAL_SIZE {
        unrelated.set_car(Value::T);
    }
    assert!(!reads.unchanged());
}

#[test]
fn empty_capture_remains_valid_across_journal_overflow() {
    let unrelated = Value::cons(Value::NIL, Value::NIL);
    let (_, reads) = capture(|| ());
    let reads = reads.expect("empty capture should produce a certificate");
    assert!(reads.reads_empty_for_test());
    for _ in 0..=JOURNAL_SIZE {
        unrelated.set_car(Value::T);
    }
    assert!(
        reads.unchanged(),
        "an empty dependency set cannot be invalidated by unrelated writes"
    );
    assert!(reads.unchanged_and_observe());
}

#[test]
fn observation_budget_and_unwind_restore_the_outer_scope() {
    let values: Vec<_> = (0..=MAX_READS)
        .map(|_| Value::cons(Value::NIL, Value::NIL))
        .collect();
    let (_, reads) = capture(|| {
        for value in &values {
            value.cons_car();
        }
    });
    assert!(reads.is_none());
    let _ = std::panic::catch_unwind(|| capture(|| panic!("unwind")));
    assert_eq!(ACTIVE.with(Cell::get), ActiveFlag::Inactive);
    let (_, reads) = capture(|| values[0].cons_car());
    assert!(reads.unwrap().unchanged());
}

#[test]
fn bulk_mutators_preserve_journal_before_read_capture_order() {
    let mut heap = crate::tagged::gc::TestHeap::new();

    fn check_journal_before_read(
        label: &str,
        owner: Value,
        mut read: impl FnMut(Value),
        mut mutate: impl FnMut(Value),
    ) {
        let (_, reads) = capture(|| {
            mutate(owner);
            read(owner);
        });
        let reads = reads.unwrap_or_else(|| {
            panic!("{label}: write-before-read capture must return a coherent certificate")
        });
        assert!(
            reads.unchanged(),
            "{label}: fresh write-before-read capture invalidated its own certificate"
        );
        assert!(
            reads.contains_owner_for_test(owner.bits()),
            "{label}: certificate must observe the mutated owner"
        );
        mutate(owner);
        assert!(
            !reads.unchanged(),
            "{label}: subsequent mutation must invalidate the certificate"
        );

        let (_, invalid) = capture(|| {
            read(owner);
            mutate(owner);
        });
        assert!(
            invalid.is_none(),
            "{label}: read-before-write capture must be rejected"
        );
    }

    let overlay = heap.alloc_overlay(crate::heap_types::OverlayDataInit {
        serial: crate::heap_types::OverlaySerialSource::Mint,
        plist: Value::NIL,
        buffer: None,
        start: 1,
        end: 2,
        front_advance: false,
        rear_advance: false,
    });
    check_journal_before_read(
        "with_overlay_data_mut",
        overlay,
        |v| {
            let _ = v.as_overlay_data();
        },
        |v| {
            v.with_overlay_data_mut(|d| d.front_advance = !d.front_advance)
                .unwrap();
        },
    );

    let bv = heap.alloc_bool_vector(8, vec![0]);
    check_journal_before_read(
        "with_bool_vector_mut",
        bv,
        |v| {
            let _ = v.as_bool_vector_obj();
        },
        |v| {
            v.with_bool_vector_mut(|_| ()).unwrap();
        },
    );

    let vec_val = Value::vector(vec![Value::fixnum(1)]);
    check_journal_before_read(
        "with_vector_data_mut",
        vec_val,
        |v| {
            let _ = v.as_vector_data();
        },
        |v| {
            v.with_vector_data_mut(|s| s[0] = Value::T).unwrap();
        },
    );
    check_journal_before_read(
        "replace_vector_data",
        Value::vector(vec![Value::fixnum(1)]),
        |v| {
            let _ = v.as_vector_data();
        },
        |v| {
            assert!(v.replace_vector_data(vec![Value::T]));
        },
    );

    let rec_val = Value::make_record(vec![Value::fixnum(1)]);
    check_journal_before_read(
        "with_record_data_mut",
        rec_val,
        |v| {
            let _ = v.as_record_data();
        },
        |v| {
            v.with_record_data_mut(|s| s[0] = Value::T).unwrap();
        },
    );
    check_journal_before_read(
        "replace_record_data",
        Value::make_record(vec![Value::fixnum(1)]),
        |v| {
            let _ = v.as_record_data();
        },
        |v| {
            assert!(v.replace_record_data(vec![Value::T]));
        },
    );

    let lam = heap.alloc_lambda(vec![Value::fixnum(1)]);
    check_journal_before_read(
        "with_closure_slots_mut(lambda)",
        lam,
        |v| {
            let _ = v.closure_slots();
        },
        |v| {
            crate::tagged::mutate::with_closure_slots_mut(v, |s| s[0] = Value::T).unwrap();
        },
    );
    check_journal_before_read(
        "replace_closure_slots(lambda)",
        heap.alloc_lambda(vec![Value::fixnum(1)]),
        |v| {
            let _ = v.closure_slots();
        },
        |v| {
            assert!(crate::tagged::mutate::replace_closure_slots(
                v,
                vec![Value::T]
            ));
        },
    );

    let ht = heap.alloc_hash_table(crate::value::LispHashTable::new(
        crate::value::HashTableTest::Eq,
    ));
    check_journal_before_read(
        "with_hash_table_mut",
        ht,
        |v| {
            let _ = v.as_hash_table();
        },
        |v| {
            v.with_hash_table_mut(|_| ()).unwrap();
        },
    );
    let ht_write = heap.alloc_hash_table(crate::value::LispHashTable::new(
        crate::value::HashTableTest::Eq,
    ));
    check_journal_before_read(
        "with_hash_table_write_inactive",
        ht_write,
        |v| {
            let _ = v.as_hash_table();
        },
        |v| {
            // SAFETY: standalone `TestHeap` has no concurrent hash mutation active.
            unsafe {
                v.with_hash_table_write_inactive(|w| {
                    let _ = w.put(Value::fixnum(1), Value::T, false);
                })
            }
            .unwrap();
        },
    );
    let ct = heap.alloc_char_table(Value::NIL, Value::NIL, 0);
    check_journal_before_read(
        "with_char_table_mut",
        ct,
        |v| {
            let _ = v.as_char_table_obj();
        },
        |v| {
            v.with_char_table_mut(|t| t.set_default(Value::T)).unwrap();
        },
    );

    let sct = heap.alloc_sub_char_table(1, 0, vec![Value::NIL; 4]);
    check_journal_before_read(
        "with_sub_char_table_write",
        sct,
        |v| {
            let _ = v.as_veclike_ptr();
        },
        |v| {
            crate::tagged::mutate::with_sub_char_table_write(v, |t| t.set_contents(0, Value::T))
                .unwrap();
        },
    );

    let ob = heap.alloc_obarray(vec![Value::NIL; 4]);
    check_journal_before_read(
        "with_obarray_mut",
        ob,
        |v| {
            let _ = v.as_obarray_obj();
        },
        |v| {
            v.with_obarray_mut(|o| o.count = o.count.wrapping_add(1))
                .unwrap();
        },
    );

    let s1 = heap.alloc_string(crate::heap_types::LispString::from_unibyte(b"abc".to_vec()));
    check_journal_before_read(
        "with_lisp_string_mut",
        s1,
        |v| {
            let _ = v.as_lisp_string();
        },
        |v| {
            v.with_lisp_string_mut(|_| ()).unwrap();
        },
    );

    let s2 = heap.alloc_string(crate::heap_types::LispString::from_unibyte(b"abc".to_vec()));
    check_journal_before_read(
        "with_string_bytes_mut",
        s2,
        |v| {
            let _ = v.as_lisp_string();
        },
        |v| {
            v.with_string_bytes_mut(|b| b[0] = b'z').unwrap();
        },
    );

    let s3 = heap.alloc_string(crate::heap_types::LispString::from_unibyte(b"abc".to_vec()));
    check_journal_before_read(
        "clear_string_contents",
        s3,
        |v| {
            let _ = v.as_lisp_string();
        },
        |v| {
            assert!(v.clear_string_contents());
        },
    );

    let s4 = heap.alloc_string(crate::heap_types::LispString::from_unibyte(b"abc".to_vec()));
    check_journal_before_read(
        "pin_string_immovable",
        s4,
        |v| {
            let _ = v.as_lisp_string();
        },
        |v| {
            assert!(v.pin_string_immovable());
        },
    );

    // clear_string_intervals on a string with intervals must also preserve journal-before-read.
    let s5 = heap.alloc_string(crate::heap_types::LispString::from_unibyte(b"abc".to_vec()));
    crate::tagged::mutate::with_string_text_props_mut(s5, |_| ()).unwrap();
    let (_, reads) = capture(|| {
        assert!(crate::tagged::mutate::clear_string_intervals(s5));
        let _ = s5.as_lisp_string();
    });
    let reads = reads.expect("clear_string_intervals write-before-read must return a certificate");
    assert!(reads.unchanged());
    assert!(reads.contains_owner_for_test(s5.bits()));

    // Wrong-subtype veclike rejections must not spuriously invalidate certificates.
    let (_, vec_reads) = capture(|| {
        let _ = vec_val.as_vector_data();
    });
    let vec_reads = vec_reads.unwrap();
    assert!(vec_val.with_overlay_data_mut(|_| ()).is_none());
    assert!(vec_val.with_record_data_mut(|_| ()).is_none());
    assert!(vec_val.with_hash_table_mut(|_| ()).is_none());
    assert!(vec_val.with_char_table_mut(|_| ()).is_none());
    assert!(vec_val.with_obarray_mut(|_| ()).is_none());
    assert!(
        vec_reads.unchanged(),
        "wrong-subtype rejections must not journal spurious writes"
    );
}

#[test]
fn capture_overflow_stats_counts_each_rejection_exactly_once() {
    let _heap = crate::tagged::gc::TestHeap::new();

    // 1. Read-limit overflow (> MAX_READS distinct owners) -> +1 read, +1 total.
    let before = capture_overflow_stats();
    let values: Vec<_> = (0..=MAX_READS)
        .map(|_| Value::cons(Value::NIL, Value::NIL))
        .collect();
    let (_, reads) = capture(|| {
        for value in &values {
            let _ = value.cons_car();
        }
    });
    assert!(reads.is_none());
    let after_read = capture_overflow_stats();
    assert_eq!(after_read.read_overflows - before.read_overflows, 1);
    assert_eq!(after_read.total() - before.total(), 1);

    // 2. Combined ReadLimit + > JOURNAL_SIZE writes -> counted ONCE (not twice!).
    let before_both = capture_overflow_stats();
    let cell = Value::cons(Value::NIL, Value::NIL);
    let (_, reads) = capture(|| {
        for value in &values {
            let _ = value.cons_car();
        }
        for _ in 0..=JOURNAL_SIZE {
            cell.set_car(Value::T);
        }
    });
    assert!(reads.is_none());
    let after_both = capture_overflow_stats();
    assert_eq!(after_both.read_overflows - before_both.read_overflows, 1);
    assert_eq!(
        after_both.journal_overflows - before_both.journal_overflows,
        0
    );
    assert_eq!(after_both.total() - before_both.total(), 1);

    // 3. Nesting-depth overflow (> MAX_DEPTH): MAX_DEPTH + 1 nested `capture()`
    //    calls all return None -> exactly MAX_DEPTH + 1 depth rejections (no
    //    extra begin()+finish() double-count!).
    fn nest(depth: usize) -> Option<CollectionReads> {
        let (_, r) = capture(|| {
            if depth > 0 {
                let _ = nest(depth - 1);
            }
        });
        r
    }
    let before_depth = capture_overflow_stats();
    assert!(nest(MAX_DEPTH).is_none());
    let after_depth = capture_overflow_stats();
    assert_eq!(
        after_depth.depth_overflows - before_depth.depth_overflows,
        (MAX_DEPTH + 1) as u64
    );
    assert_eq!(
        after_depth.total() - before_depth.total(),
        (MAX_DEPTH + 1) as u64
    );

    // 4. Journal overflow (> JOURNAL_SIZE writes during one capture) -> +1 journal, +1 total.
    let before_journal = capture_overflow_stats();
    let (_, reads) = capture(|| {
        for _ in 0..=JOURNAL_SIZE {
            cell.set_car(Value::T);
        }
    });
    assert!(reads.is_none());
    let after_journal = capture_overflow_stats();
    assert_eq!(
        after_journal.journal_overflows - before_journal.journal_overflows,
        1
    );
    assert_eq!(after_journal.total() - before_journal.total(), 1);

    // 5. Coherence rejection (observed dependency mutated during capture) -> +1 coherence, +1 total.
    let before_coherence = capture_overflow_stats();
    let (_, reads) = capture(|| {
        let _ = cell.cons_car();
        cell.set_car(Value::NIL);
    });
    assert!(reads.is_none());
    let after_coherence = capture_overflow_stats();
    assert_eq!(
        after_coherence.coherence_rejections - before_coherence.coherence_rejections,
        1
    );
    assert_eq!(after_coherence.total() - before_coherence.total(), 1);
}

#[test]
fn chartab_direct_writes_invalidate_top_level_table_observation_without_category_tick() {
    let _heap = crate::tagged::gc::TestHeap::new();
    let table = Value::make_char_table(Value::NIL, Value::NIL, 0);
    // Pre-populate ASCII sub-table and non-ASCII sub-table chain so subsequent
    // writes hit the existing-sub-table paths (`chartab.rs:167, 238`).
    crate::chartab::char_table_set_char_direct(
        table,
        b'x' as i64,
        Value::fixnum(1),
        crate::tagged::SymbolMode::Bare,
    );
    crate::chartab::char_table_set_char_direct(
        table,
        0x3042,
        Value::fixnum(1),
        crate::tagged::SymbolMode::Bare,
    );

    // Pure top-level observation (never calls `char_table_category_bit_runs`,
    // so `category_watched_tick` is NOT involved — directly proves lines 167 & 238!).
    let (_, cert_ascii_char) = capture(|| {
        let _ = table.as_char_table_obj().unwrap().defalt();
    });
    let cert_ascii_char = cert_ascii_char.unwrap();
    assert!(cert_ascii_char.unchanged());
    crate::chartab::char_table_set_char_direct(
        table,
        b'x' as i64,
        Value::fixnum(2),
        crate::tagged::SymbolMode::Bare,
    );
    assert!(
        !cert_ascii_char.unchanged(),
        "F2: char_table_set_char_direct ASCII fast path must journal top-level table"
    );

    let (_, cert_non_ascii_char) = capture(|| {
        let _ = table.as_char_table_obj().unwrap().defalt();
    });
    let cert_non_ascii_char = cert_non_ascii_char.unwrap();
    crate::chartab::char_table_set_char_direct(
        table,
        0x3042,
        Value::fixnum(2),
        crate::tagged::SymbolMode::Bare,
    );
    assert!(
        !cert_non_ascii_char.unchanged(),
        "F2: char_table_set_char_direct non-ASCII existing sub-table path must journal top-level table"
    );

    let (_, cert_range) = capture(|| {
        let _ = table.as_char_table_obj().unwrap().defalt();
    });
    let cert_range = cert_range.unwrap();
    crate::chartab::char_table_set_range_direct(
        table,
        0x3042,
        0x3044,
        Value::fixnum(3),
        crate::tagged::SymbolMode::Bare,
    );
    assert!(
        !cert_range.unchanged(),
        "F2: char_table_set_range_direct existing sub-table path must journal top-level table"
    );
}

#[test]
fn capture_normalized_rebases_category_watched_tick_for_inner_scope_only() {
    let _heap = crate::tagged::gc::TestHeap::new();
    let table = Value::make_char_table(Value::NIL, Value::NIL, 0);
    let bv = crate::boolvec::make_bool_vector_from_words(128, vec![0, 0]);
    crate::chartab::char_table_set_char_direct(
        table,
        b'x' as i64,
        bv,
        crate::tagged::SymbolMode::Bare,
    );

    // 1. Standalone `capture_normalized`: normalization reads the category table
    //    (recording category_watched_tick and marking `bv`), then mutates `bv`.
    //    Rebasing `category_watched_tick` lets the normalized capture succeed,
    //    and a subsequent mutation after capture invalidates it.
    let mut state = (table, bv);
    let (_, inner) = capture_normalized(
        &mut state,
        |(t, b)| {
            let _ = crate::chartab::char_table_category_bit_runs(*t, u128::MAX);
            b.with_bool_vector_mut(|obj| obj.words_mut()[1] |= 1u64 << (b'|' - 64))
                .unwrap();
        },
        |(t, _)| crate::chartab::char_table_category_bit_runs(*t, u128::MAX),
    );
    let inner = inner.expect("F7: capture_normalized must rebase category_watched_tick");
    assert!(inner.unchanged());
    bv.with_bool_vector_mut(|obj| obj.words_mut()[1] &= !(1u64 << (b'|' - 64)))
        .unwrap();
    assert!(!inner.unchanged());

    // 2. Inside an enclosing `capture`: the enclosing scope keeps its
    //    pre-normalization tick and MUST reject when normalization mutates `bv`.
    let (_, outer) = capture(|| {
        let _ = crate::chartab::char_table_category_bit_runs(table, u128::MAX);
        let (_, inner2) = capture_normalized(
            &mut state,
            |(t, b)| {
                let _ = crate::chartab::char_table_category_bit_runs(*t, u128::MAX);
                b.with_bool_vector_mut(|obj| obj.words_mut()[1] |= 1u64 << (b'|' - 64))
                    .unwrap();
            },
            |(t, _)| crate::chartab::char_table_category_bit_runs(*t, u128::MAX),
        );
        assert!(inner2.is_some());
    });
    assert!(
        outer.is_none(),
        "F7: enclosing capture must still reject when inner normalization mutates a watched bool-vector"
    );
}

#[test]
fn capture_retry_reset_clears_only_inner_attempt_and_preserves_enclosing_capture() {
    let pass1_only = Value::cons(Value::fixnum(1), Value::NIL);
    let pass2_read = Value::cons(Value::fixnum(2), Value::NIL);

    // 1. Standalone retry reset: pass 1 reads `pass1_only` and records a
    //    text-prop watched dependency, then mutates both before retrying.
    //    `reset_for_retry` drops pass 1's stale reads and ticks so pass 2's
    //    certificate is valid and still detects post-capture writes to `pass2_read`.
    let mut state = (pass1_only, pass2_read);
    let (_, cert) = capture_normalized_with_retry_for_memo(
        ReleasableMemoKind::Query,
        &mut state,
        |_| {},
        |(c1, c2), retry_reset| {
            let _ = c1.cons_car();
            record_text_prop_watched_dependency();
            c1.set_car(Value::fixnum(10));
            store_state::bump_current_text_prop_watched_tick();
            retry_reset.reset_for_retry();
            // Fresh pass 2 reads `c2` and records post-mutation text-prop tick.
            let _ = c2.cons_car();
            record_text_prop_watched_dependency();
        },
    );
    let cert = cert.expect("retry reset must yield a valid certificate for pass 2");
    assert!(cert.unchanged());
    // Mutating `pass1_only` after capture does not invalidate pass 2.
    pass1_only.set_car(Value::fixnum(11));
    assert!(cert.unchanged());
    // Mutating `pass2_read` after capture MUST invalidate pass 2.
    pass2_read.set_car(Value::fixnum(20));
    assert!(!cert.unchanged());

    // 2. Inside an enclosing capture: resetting the inner capture must NOT
    //    clear or rebase the outer capture's pre-mutation reads.
    let (_, outer) = capture(|| {
        let _ = pass1_only.cons_car();
        let (_, inner) = capture_normalized_with_retry_for_memo(
            ReleasableMemoKind::Query,
            &mut state,
            |_| {},
            |(c1, c2), retry_reset| {
                let _ = c1.cons_car();
                c1.set_car(Value::fixnum(12));
                retry_reset.reset_for_retry();
                let _ = c2.cons_car();
            },
        );
        assert!(
            inner.as_ref().is_some_and(CollectionReads::unchanged),
            "inner retry certificate must stay valid"
        );
    });
    assert!(
        outer.is_none(),
        "enclosing capture must still detect mutations made before inner reset_for_retry"
    );
}

#[test]
fn overflowed_capture_stops_publishing_to_observed_envelope_1167() {
    struct ObservedModeGuard;
    impl Drop for ObservedModeGuard {
        fn drop(&mut self) {
            force_compiled_journal_for_test(None);
        }
    }
    force_compiled_journal_for_test(Some(CompiledJournalMode::Observed));
    let _mode = ObservedModeGuard;
    let tracked = Value::cons(Value::fixnum(1), Value::NIL);
    let (_, retained_cert) = capture(|| tracked.cons_car());
    let retained_cert = retained_cert.expect("retained certificate");
    assert!(retained_cert.unchanged());

    let overflow_cells: Vec<Value> = (0..=MAX_READS)
        .map(|i| Value::cons(Value::fixnum(i as i64), Value::NIL))
        .collect();
    let post_overflow_reads: Vec<Value> = (0..256)
        .map(|i| Value::cons(Value::fixnum(i as i64), Value::NIL))
        .collect();
    let post_overflow_writes: Vec<Value> = (0..64)
        .map(|i| Value::cons(Value::fixnum(i as i64), Value::NIL))
        .collect();

    let (_, overflowed) = capture(|| {
        for cell in &overflow_cells {
            let _ = cell.cons_car();
        }
        // Capture is now overflowed (`ReadLimit`). Subsequent reads and
        // projected writes must NOT publish new owners into `ObservedEnvelope`
        // or `observation_radix`, while writes must still journal mutations for
        // previously retained certificates.
        OBSERVED_OWNER_PUBLICATIONS.with(|count| count.set(0));
        let owners_before = with_state(|state| state.borrow().observed.owner_count_for_test());

        for cell in &post_overflow_reads {
            let _ = cell.cons_car();
        }
        for cell in &post_overflow_writes {
            cell.set_car(Value::T);
        }
        // Mutating an already-tracked cons cell must still advance the write
        // journal and invalidate `retained_cert`.
        tracked.set_car(Value::fixnum(99));

        let publications_after = OBSERVED_OWNER_PUBLICATIONS.with(Cell::get);
        let owners_after = with_state(|state| state.borrow().observed.owner_count_for_test());
        assert_eq!(
            publications_after, 0,
            "overflowed capture must not publish new owners into observation_radix"
        );
        assert_eq!(
            owners_after, owners_before,
            "overflowed capture must not grow ObservedEnvelope::owners"
        );
    });
    assert!(overflowed.is_none(), "overflowed capture must return None");
    assert!(
        !retained_cert.unchanged(),
        "writes during an overflowed capture must still invalidate retained certificates"
    );
}

#[test]
fn pause_capture_observations_skips_reads_and_preserves_writes_1167() {
    struct ObservedModeGuard;
    impl Drop for ObservedModeGuard {
        fn drop(&mut self) {
            force_compiled_journal_for_test(None);
        }
    }
    force_compiled_journal_for_test(Some(CompiledJournalMode::Observed));
    let _mode = ObservedModeGuard;

    let before_cell = Value::cons(Value::fixnum(1), Value::NIL);
    let paused_only_cell = Value::cons(Value::fixnum(2), Value::NIL);
    let after_cell = Value::cons(Value::fixnum(3), Value::NIL);
    let nested_cell = Value::cons(Value::fixnum(4), Value::NIL);

    // 1. Reads inside a paused region neither enter the outer capture nor
    //    publish into ObservedEnvelope; nested captures inside the paused
    //    region work independently; post-pause reads resume normally.
    let (_, cert) = capture(|| {
        let _ = before_cell.cons_car();
        assert!(is_active());
        OBSERVED_OWNER_PUBLICATIONS.with(|count| count.set(0));
        let owners_before = with_state(|state| state.borrow().observed.owner_count_for_test());
        with_paused_capture_observations(|| {
            assert!(!is_active());
            assert!(!capture_active_for_test());
            assert_eq!(journal_policy_for_test(), JournalPolicyForTest::JournalOnly);
            let _ = paused_only_cell.cons_car();
            assert_eq!(
                OBSERVED_OWNER_PUBLICATIONS.with(Cell::get),
                0,
                "paused reads must not publish into observation_radix"
            );
            assert_eq!(
                with_state(|state| state.borrow().observed.owner_count_for_test()),
                owners_before,
                "paused reads must not grow ObservedEnvelope::owners"
            );

            // Re-entrant nested capture inside the paused region works on its own.
            let (_, nested) = capture(|| {
                assert!(is_active());
                let _ = nested_cell.cons_car();
            });
            let nested = nested.expect("nested capture inside paused region must succeed");
            assert!(nested.unchanged());
            nested_cell.set_car(Value::fixnum(40));
            assert!(!nested.unchanged());
            assert!(!is_active());
        });
        assert!(is_active());
        assert_eq!(
            journal_policy_for_test(),
            JournalPolicyForTest::JournalAndObserve
        );
        let _ = after_cell.cons_car();
    });
    let cert = cert.expect("outer capture must succeed across read-only pause");
    assert!(cert.unchanged());
    // Mutating `paused_only_cell` must NOT invalidate the outer certificate.
    paused_only_cell.set_car(Value::fixnum(20));
    assert!(cert.unchanged());
    // Mutating `after_cell` MUST invalidate the outer certificate.
    after_cell.set_car(Value::fixnum(30));
    assert!(!cert.unchanged());

    // 2. Mutating a previously observed cell WHILE paused MUST still invalidate
    //    the enclosing capture because write journaling stays active.
    let (_, invalidated) = capture(|| {
        let _ = before_cell.cons_car();
        with_paused_capture_observations(|| {
            before_cell.set_car(Value::fixnum(10));
        });
    });
    assert!(
        invalidated.is_none(),
        "mutation to a pre-pause read during pause must invalidate enclosing capture"
    );

    // 3. Unwinding (panic) inside a paused region restores the enclosing scope.
    let (_, after_panic) = capture(|| {
        let _ = before_cell.cons_car();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_paused_capture_observations(|| {
                assert!(!is_active());
                panic!("simulated unwind inside paused region");
            });
        }));
        assert!(caught.is_err());
        assert!(is_active());
        let _ = after_cell.cons_car();
    });
    let after_panic = after_panic.expect("outer capture must recover after panic in paused region");
    assert!(after_panic.unchanged());
    after_cell.set_car(Value::fixnum(31));
    assert!(!after_panic.unchanged());

    // 4. Switching to a foreign World while paused and reading there must
    //    still reject the paused capture via `ForeignRead`.
    let foreign_cell = Value::cons(Value::fixnum(5), Value::NIL);
    let original_world = ObservationWorld::current();
    let foreign_world = ObservationWorld::default();
    let before_foreign = capture_overflow_stats().foreign_rejections;
    let (_, foreign_rejected) = capture(|| {
        let _ = before_cell.cons_car();
        with_paused_capture_observations(|| {
            foreign_world.install(crate::tagged::gc::BarrierWindow::NONE);
            let _ = foreign_cell.cons_car();
            original_world.install(crate::tagged::gc::BarrierWindow::NONE);
        });
    });
    assert!(
        foreign_rejected.is_none(),
        "foreign-World read during paused capture must reject with ForeignRead"
    );
    assert!(
        capture_overflow_stats().foreign_rejections > before_foreign,
        "foreign-World rejection counter must increment"
    );

    // 5. `CaptureRetryReset::reset_for_retry` called while paused must NOT
    //    reset a nested capture opened inside the paused region.
    let mut retry_state = (before_cell, after_cell);
    let (_, outer_retry) = capture_normalized_with_retry_for_memo(
        ReleasableMemoKind::Query,
        &mut retry_state,
        |_| {},
        |(c1, c2), retry_reset| {
            let _ = c1.cons_car();
            with_paused_capture_observations(|| {
                let (_, inner) = capture(|| {
                    let _ = c2.cons_car();
                    // Must be a no-op because `retry_reset` belongs to the
                    // parked outer capture (`paused_depth == 0`), not this
                    // nested capture (`paused_depth == 1`).
                    retry_reset.reset_for_retry();
                });
                let inner = inner.expect("nested capture must stay intact");
                c2.set_car(Value::fixnum(32));
                assert!(
                    !inner.unchanged(),
                    "nested capture must retain its read of c2 after outer retry_reset.reset_for_retry()"
                );
            });
        },
    );
    assert!(outer_retry.is_some());
}

#[test]
fn overflow_then_retry_reset_and_mixed_nested_overflow_1167() {
    struct ObservedModeGuard;
    impl Drop for ObservedModeGuard {
        fn drop(&mut self) {
            force_compiled_journal_for_test(None);
        }
    }
    force_compiled_journal_for_test(Some(CompiledJournalMode::Observed));
    let _mode = ObservedModeGuard;

    let overflow_cells: Vec<Value> = (0..=MAX_READS)
        .map(|i| Value::cons(Value::fixnum(i as i64), Value::NIL))
        .collect();
    let fresh = Value::cons(Value::fixnum(777), Value::NIL);

    // 1. After overflow, reading `fresh` populates RECENT_READS while skipping
    //    ObservedEnvelope publication; `reset_for_retry()` clears RECENT_READS
    //    so re-reading `fresh` publishes and tracks it accurately.
    let mut state = fresh;
    let (_, cert) = capture_normalized_with_retry_for_memo(
        ReleasableMemoKind::Query,
        &mut state,
        |_| {},
        |cell, retry_reset| {
            for c in &overflow_cells {
                let _ = c.cons_car();
            }
            // Overflowed: reading `cell` must NOT publish it yet.
            let _ = cell.cons_car();
            assert!(!observed_already_published_for_test(cell.bits()));

            retry_reset.reset_for_retry();
            // Fresh attempt: reading `cell` MUST publish and track it.
            let _ = cell.cons_car();
            assert!(observed_already_published_for_test(cell.bits()));
        },
    );
    let cert = cert.expect("reset_for_retry after overflow must yield a valid certificate");
    assert!(cert.unchanged());
    fresh.set_car(Value::fixnum(888));
    assert!(!cert.unchanged());

    // 2. Mixed nested overflow: outer overflowed + inner non-overflowed must
    //    still publish and record reads for the inner capture.
    let inner_cell = Value::cons(Value::fixnum(999), Value::NIL);
    let (_, outer) = capture(|| {
        for c in &overflow_cells {
            let _ = c.cons_car();
        }
        let (_, inner) = capture(|| {
            let _ = inner_cell.cons_car();
        });
        let inner =
            inner.expect("non-overflowed inner capture inside overflowed outer must succeed");
        assert!(observed_already_published_for_test(inner_cell.bits()));
        assert!(inner.unchanged());
        inner_cell.set_car(Value::fixnum(1000));
        assert!(!inner.unchanged());
    });
    assert!(outer.is_none());
}

#[test]
fn collection_read_scope_finish_into_merges_and_detects_mutation() {
    let cell_a = Value::cons(Value::fixnum(10), Value::NIL);
    let cell_b = Value::cons(Value::fixnum(20), Value::NIL);

    let mut combined = capture(|| ()).1.expect("empty capture succeeds");
    let scope_a = CollectionReadScope::begin();
    let _ = cell_a.cons_car();
    assert!(scope_a.finish_into(&mut combined));
    assert!(combined.unchanged());

    let scope_b = CollectionReadScope::begin();
    let _ = cell_a.cons_car();
    let _ = cell_b.cons_car();
    assert!(scope_b.finish_into(&mut combined));
    assert!(combined.unchanged());

    let mut target = capture(|| ()).1.expect("empty capture succeeds");
    assert!(target.try_merge_verified_ref(&combined));
    assert!(target.unchanged());

    cell_b.set_car(Value::fixnum(21));
    assert!(!combined.unchanged());
    assert!(!target.unchanged());
    let mut fresh = capture(|| ()).1.expect("empty capture succeeds");
    assert!(
        !fresh.try_merge_verified_ref(&combined),
        "merging a stale CollectionReads by ref must fail"
    );
}

#[test]
fn collection_read_scope_finish_into_rejects_unadmitted_depth_overflow_without_corrupting_outer_scopes()
 {
    let cell = Value::cons(Value::fixnum(1), Value::NIL);
    let mut target = capture(|| {
        let _ = cell.cons_car();
    })
    .1
    .expect("empty target capture succeeds");
    assert!(target.unchanged());

    let before_overflows = capture_overflow_stats().depth_overflows;
    let mut outer_scopes = Vec::with_capacity(MAX_DEPTH);
    for _ in 0..MAX_DEPTH {
        outer_scopes.push(CollectionReadScope::begin());
    }

    // The (MAX_DEPTH + 1)-th scope is unadmitted (`active == false`).
    // Finishing it via `finish_into` must record a depth overflow, invalidate
    // `target`, return `false`, and leave all `MAX_DEPTH` active outer scopes
    // intact so their subsequent `finish()`/`Drop` calls do not panic.
    let overflow_scope = CollectionReadScope::begin();
    assert!(
        !overflow_scope.finish_into(&mut target),
        "unadmitted overflow scope must return false from finish_into"
    );
    assert!(
        !target.unchanged(),
        "failed finish_into on overflow scope must invalidate target"
    );
    assert!(
        capture_overflow_stats().depth_overflows > before_overflows,
        "overflow finish_into must increment depth_overflows"
    );

    // Unwind all `MAX_DEPTH` active outer scopes in LIFO order: each was
    // marked `DepthLimit` by the 9th `begin()` so `finish()` returns `None`,
    // and crucially none of them panic or corrupt the TLS capture stack.
    while let Some(scope) = outer_scopes.pop() {
        assert!(
            scope.finish().is_none(),
            "depth-overflowed outer scope must cleanly return None without panicking"
        );
    }
    assert!(
        !is_active(),
        "TLS capture stack must be empty after unwinding"
    );
    let (_, fresh) = capture(|| {
        let _ = cell.cons_car();
    });
    assert!(
        fresh.is_some(),
        "subsequent capture must succeed cleanly after overflowed finish_into"
    );
}

#[cfg(test)]
#[path = "fast_paths_test.rs"]
mod fast_paths;
