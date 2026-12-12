//! Live deletion undo state, with expectations captured from GNU Emacs 31.1.
//! GNU undo.c:163-190 records point, marker adjustments, then deleted text;
//! insdel.c:2023-2037 relocates markers even when undo is disabled.
use neovm_value::intern::intern;

use neovm_edit::buffer::{CharPos0, TextPositionAnchor};

use crate::emacs_core::print::print_value;
use neovm_value::value::Value;

use neovm_edit::buffer::*;

use neovm_edit::buffer::{InsertionType, UndoRecording};

#[test]
fn deletion_without_extraction_moves_the_propertied_undo_string() {
    use neovm_value::value::borrow_string_text_properties_table_for_value;
    use neovm_value::value::text_props::text_property_table_clones_for_test;

    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.current_buffer_id().unwrap();
    buffers.insert_into_buffer(id, "aé中bcd").unwrap();
    let buffer = buffers.get_mut(id).unwrap();
    let range = buffer.edit_range_for_char_range(CharRange::from_usize(1, 4));
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    assert!(buffer.text_props_put_property_in_emacs_byte_range(range.byte_range(), face, bold));
    buffer.set_undo_list(Value::NIL);

    let before = text_property_table_clones_for_test();
    buffers.delete_buffer_measured_region(id, range).unwrap();
    let clones = text_property_table_clones_for_test() - before;

    let buffer = buffers.get(id).unwrap();
    assert_eq!(buffer.buffer_string(), "acd");
    let entry = buffer.get_undo_list().cons_car();
    let deleted = entry.cons_car();
    assert_eq!(deleted.as_utf8_str(), Some("é中b"));
    assert_eq!(entry.cons_cdr(), Value::fixnum(2));
    let props = borrow_string_text_properties_table_for_value(deleted).unwrap();
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::ZERO, face),
        Some(bold)
    );
    assert_eq!(clones, 0, "the delete plan already owns the undo string");
}

#[test]
fn deletion_with_extraction_preserves_return_and_undo_text_properties() {
    let mut context = crate::test_utils::new_context();
    let result = context
        .eval_str(
            r#"(progn
                 (set-buffer (get-buffer-create " *extract-undo*"))
                 (insert "aé中bcd")
                 (put-text-property 2 5 'face 'bold)
                 (setq buffer-undo-list nil)
                 (let* ((deleted (delete-and-extract-region 2 5))
                        (entry (car buffer-undo-list))
                        (recorded (car entry)))
                   (list (buffer-string)
                         (substring-no-properties deleted)
                         (get-text-property 0 'face deleted)
                         (substring-no-properties recorded)
                         (get-text-property 0 'face recorded)
                         (cdr entry))))"#,
        )
        .unwrap();
    assert_eq!(
        print_value(&result).into_lisp_text(),
        r#"("acd" "é中b" bold "é中b" bold 2)"#
    );
}

#[test]
fn deletion_enabled_at_commit_reads_live_marker_chain() {
    crate::test_utils::init_test_tracing();
    assert_live_delete(UndoRecording::Enabled, UndoRecording::Enabled);
}

#[test]
fn deletion_enabling_undo_after_prepare_records_live_markers() {
    crate::test_utils::init_test_tracing();
    assert_live_delete(UndoRecording::Disabled, UndoRecording::Enabled);
}

#[test]
fn deletion_disabling_undo_after_prepare_still_relocates_markers() {
    crate::test_utils::init_test_tracing();
    assert_live_delete(UndoRecording::Enabled, UndoRecording::Disabled);
}

#[test]
fn deletion_disabled_at_commit_still_relocates_live_markers() {
    crate::test_utils::init_test_tracing();
    assert_live_delete(UndoRecording::Disabled, UndoRecording::Disabled);
}

fn assert_live_delete(prepared: UndoRecording, committed: UndoRecording) {
    let mut buffers = BufferManager::new();
    let id = buffers.current_buffer_id().unwrap();
    buffers.insert_into_buffer(id, "aé中bcd").unwrap();
    let specifications = [
        (3, InsertionType::After),
        (2, InsertionType::Before),
        (4, InsertionType::After),
        (4, InsertionType::Before),
        (5, InsertionType::After),
    ];
    let mut ids = Vec::new();
    let mut markers = Vec::new();
    for (pos, insertion_type) in specifications {
        let marker_ptr = buffers.create_marker_at_anchor(
            id,
            anchor(buffers.get(id).unwrap(), pos),
            insertion_type,
        );
        // SAFETY: the pointer is the live node just returned. Nothing collects
        // before `MarkerRef::new` returns. The chain is weak and is not a root.
        let marker_ref = unsafe { neovm_edit::buffer::MarkerRef::new(marker_ptr) };
        ids.push(marker_ref);
        markers.push(buffers.marker_value(marker_ref).unwrap());
    }
    let live = buffers.get_mut(id).unwrap();
    live.set_modified(false);
    neovm_edit::test_support::authority::save_point_before_command_for_test(
        live,
        id,
        CharPos0::new(6),
    );
    live.set_undo_list(match prepared {
        UndoRecording::Enabled => Value::NIL,
        UndoRecording::Disabled => Value::T,
    });
    let range = live.edit_range_for_char_range(neovm_edit::buffer::CharRange::from_usize(1, 4));
    let plan = live.delete_text_plan_for_range(range);
    // Plan preparation grants no authority over marker state. Move, attach,
    // and detach markers before commit without changing measured text.
    let moved = anchor(live, 2);
    live.move_marker_ref_to_anchor(ids[0], moved);
    buffers.remove_marker(ids[2]);
    let anchor = anchor(buffers.get(id).unwrap(), 3);
    let late_ptr = buffers.create_marker_at_anchor(id, anchor, InsertionType::Before);
    // SAFETY: the pointer is the live node just returned. Nothing collects
    // before `MarkerRef::new` returns. The chain is weak and is not a root.
    markers.push(
        buffers
            .marker_value(unsafe { neovm_edit::buffer::MarkerRef::new(late_ptr) })
            .unwrap(),
    );
    let live = buffers.get_mut(id).unwrap();
    live.set_undo_list(match committed {
        UndoRecording::Enabled => Value::NIL,
        UndoRecording::Disabled => Value::T,
    });
    live.execute_delete_text_plan(plan);
    let positions = markers
        .iter()
        .map(|m| {
            let data = m.as_marker_data().unwrap();
            if data.buffer_id().is_some() {
                Value::fixnum(data.charpos.get() as i64 + 1)
            } else {
                Value::NIL
            }
        })
        .collect();
    let result = Value::list(vec![
        Value::string(&live.buffer_string()),
        Value::fixnum(live.point_char_pos().to_lisp().as_i64()),
        Value::list(positions),
        normalized_undo(live.get_undo_list(), &markers),
    ]);
    let expected = match committed {
        UndoRecording::Enabled => include_str!("delete-enabled.expect"),
        UndoRecording::Disabled => include_str!("delete-disabled.expect"),
    };
    assert_eq!(print_value(&result).into_lisp_text(), expected.trim_end());
}

fn anchor(buffer: &Buffer, position: usize) -> TextPositionAnchor {
    let chars = CharPos0::new(position);
    TextPositionAnchor::new(chars, buffer.char_pos_to_emacs_byte_pos_for_test(chars))
}

fn normalized_undo(mut undo: Value, markers: &[Value]) -> Value {
    if undo.is_t() {
        return undo;
    }
    let mut entries = Vec::new();
    while undo.is_cons() {
        let entry = undo.cons_car();
        entries.push(
            if entry.is_cons() && entry.cons_car().as_marker_data().is_some() {
                let index = markers
                    .iter()
                    .position(|m| m.bits() == entry.cons_car().bits())
                    .unwrap();
                Value::cons(
                    Value::from_sym_id(intern((&format!("m{index}")).as_ref())),
                    entry.cons_cdr(),
                )
            } else {
                entry
            },
        );
        undo = undo.cons_cdr();
    }
    Value::list(entries)
}
