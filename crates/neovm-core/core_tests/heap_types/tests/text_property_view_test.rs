use super::LispString;
use crate::buffer::text_props::{
    EmptyTextProperties, TextPropertyTable, text_property_table_clones_for_test,
};
use crate::buffer::{CharLen, CharPos0, CharRange, EmacsByteRange};
use crate::emacs_core::value::Value;
use neovm_value::test_support::authority::reset_text_property_table_clones_for_test;
use neovm_value::value::{
    HashTableTest, HashTableWeakness, borrow_string_text_properties_table_for_value,
};

#[test]
fn empty_text_properties_can_cross_threads_without_a_table() {
    let empty = EmptyTextProperties::new();
    std::thread::spawn(move || {
        let view = empty.view();
        assert!(view.is_empty());
        assert!(view.as_table().is_none());
        assert_eq!(view.mutation_tick(), 0);
        assert!(
            view.object_interval_runs_for_char_len(CharLen::new(3))
                .is_empty()
        );
    })
    .join()
    .expect("empty property state is independent of a heap");
}

#[test]
fn interval_free_reads_never_attach_table_storage() {
    let string = LispString::from_utf8("abc");
    reset_text_property_table_clones_for_test();
    for _ in 0..8 {
        let view = string.intervals();
        assert!(view.as_table().is_none());
        assert!(view.is_empty());
        assert_eq!(view.mutation_tick(), 0);
        assert_eq!(
            view.get_property_at_char_pos(CharPos0::ZERO, Value::T),
            None
        );
        let mut roots = Vec::new();
        view.for_each_root(|value| roots.push(value));
        assert!(roots.is_empty());
    }
    assert!(!string.has_intervals());
    assert_eq!(text_property_table_clones_for_test(), 0);
}

#[test]
fn attached_empty_table_stays_distinct_from_absence() {
    let string = LispString::from_utf8("abc").with_text_properties(TextPropertyTable::new());
    let view = string.intervals();
    assert!(view.is_empty());
    assert!(view.as_table().is_some());
    assert!(string.has_intervals());
    let cloned = string.clone();
    assert!(cloned.has_intervals());
    assert!(cloned.intervals().as_table().is_some());
}

#[test]
fn copying_a_view_does_not_clone_its_table() {
    let mut string = LispString::from_utf8("abc");
    let _ = string.intervals_mut();
    reset_text_property_table_clones_for_test();
    let view = string.intervals();
    let copy = view;
    assert!(std::ptr::eq(
        view.as_table().unwrap(),
        copy.as_table().unwrap(),
    ));
    assert_eq!(text_property_table_clones_for_test(), 0);
    let owned = copy.to_owned_table();
    assert!(owned.is_empty());
    assert_eq!(text_property_table_clones_for_test(), 1);
}

#[test]
fn clearing_an_attached_table_restores_the_empty_state() {
    let mut string = LispString::from_utf8("abc");
    let _ = string.intervals_mut();
    assert!(string.intervals().as_table().is_some());
    string.clear_intervals();
    assert!(!string.has_intervals());
    assert!(string.intervals().as_table().is_none());
}

#[test]
fn buffer_read_view_roots_shared_plist_after_string_sweep() {
    let mut eval = Box::new(crate::test_utils::new_context());
    eval.setup_thread_locals();
    let buffer_id = eval.edit.buffers.create_buffer("read-view-gc");
    let name = Value::symbol("read-view-gc-property");
    let (table, buffer_plist, payload) = {
        let buffer = eval.edit.buffers.get_mut(buffer_id).unwrap();
        buffer.insert("abc");
        let payload = Value::vector(vec![Value::string("retained plist operand")]);
        assert!(buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::from_usize(0, 3),
            name,
            payload,
        ));
        let runs = buffer.expose_text_props_object_interval_plist_runs();
        assert_eq!(runs.len(), 1);
        (buffer.text_props_snapshot(), runs[0].2, payload)
    };
    // The snapshot is a native shallow copy of real buffer storage.
    let view = table.read_view();
    let view_roots = eval
        .owned_root_retainer()
        .retain_text_property_read_view(Some(&view))
        .unwrap();
    let published = Value::heap_string(LispString::from_utf8("abc").with_text_properties(table));
    let string_root = eval.retain_gc_roots([published]);
    let string_plist = borrow_string_text_properties_table_for_value(published)
        .unwrap()
        .expose_properties_plist_at_char_pos(CharPos0::ZERO);
    assert_eq!(buffer_plist.bits(), string_plist.bits());

    // Weak values expose actual sweep results without reading freed objects.
    let witnesses = Value::hash_table_with_options(
        HashTableTest::Eq,
        4,
        Some(HashTableWeakness::Value),
        1.5,
        0.8125,
    );
    let _witness_root = eval.retain_gc_roots([witnesses]);
    let slots = [1, 2, 3, 4].map(Value::fixnum);
    let values = [published, buffer_plist, buffer_plist.cons_cdr(), payload];
    witnesses
        .with_hash_table_mut(|table| {
            for (slot, value) in slots.into_iter().zip(values) {
                table.insert(slot.to_hash_key(&HashTableTest::Eq), slot, value);
            }
        })
        .unwrap();
    let surviving = || {
        let table = witnesses.as_hash_table().unwrap();
        slots.map(|slot| {
            table
                .data
                .get(&slot.to_hash_key(&HashTableTest::Eq))
                .map(|value| value.bits())
        })
    };
    let all_live = values.map(|value| Some(value.bits()));
    eval.gc_collect_exact();
    assert_eq!(surviving(), all_live);

    drop(string_root);
    eval.gc_collect_exact();
    let plist_live = [None, all_live[1], all_live[2], all_live[3]];
    assert_eq!(surviving(), plist_live, "the published string is swept");

    // Detach the buffer's spine without an undo record retaining it. Only
    // the view's root lease now owns the detached plist graph.
    eval.edit
        .buffers
        .clear_inserted_plain_text_properties_in_char_range(buffer_id, CharRange::from_usize(0, 3))
        .unwrap();
    eval.gc_collect_exact();
    assert_eq!(surviving(), plist_live);
    let retained = view.get_property_at_char_pos(CharPos0::ZERO, name).unwrap();
    assert_eq!(retained.bits(), payload.bits());
    assert_eq!(
        retained.as_vector_data().unwrap().at(0).as_utf8_str(),
        Some("retained plist operand")
    );

    drop(view);
    drop(view_roots);
    eval.gc_collect_exact();
    assert_eq!(
        surviving(),
        [None; 4],
        "dropping the view releases its plist"
    );
}

#[test]
fn string_property_copies_and_empty_concat_keep_properties_and_revision_ticks() {
    let mut eval = Box::new(crate::test_utils::new_context());
    eval.setup_thread_locals();
    {
        let face = Value::symbol("face");
        let mut string = LispString::from_utf8("abc");
        string.intervals_mut().put_property_in_char_range(
            crate::buffer::CharRange::from_usize(0, 3),
            face,
            Value::T,
        );
        let tick = string.intervals().mutation_tick();
        let syntax_tick = string.intervals().as_table().unwrap().syntax_prop_tick();

        let cloned = string.clone();
        assert_eq!(cloned.intervals().mutation_tick(), tick);
        assert_eq!(
            cloned
                .intervals()
                .get_property_at_char_pos(CharPos0::new(1), face),
            Some(Value::T),
        );

        let sliced = string.slice(1, 3).unwrap();
        assert_eq!(sliced.as_bytes(), b"bc");
        assert_eq!(
            sliced
                .intervals()
                .get_property_at_char_pos(CharPos0::ZERO, face),
            Some(Value::T),
        );

        let concatenated = string.concat(&LispString::from_utf8("x"));
        assert_eq!(concatenated.as_bytes(), b"abcx");
        assert_eq!(concatenated.intervals().mutation_tick(), tick + 1);
        assert_eq!(
            concatenated
                .intervals()
                .as_table()
                .unwrap()
                .syntax_prop_tick(),
            syntax_tick + 1,
        );
        assert_eq!(
            concatenated
                .intervals()
                .get_property_at_char_pos(CharPos0::new(2), face),
            Some(Value::T),
        );
        assert_eq!(
            concatenated
                .intervals()
                .get_property_at_char_pos(CharPos0::new(3), face),
            None,
        );
    }
    eval.shutdown().expect("finish owner-local property heap");
}
