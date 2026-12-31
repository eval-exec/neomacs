use super::*;
use crate::buffer::InsertionType;

fn state(
    pt_byte: usize,
    pt: usize,
    begv_byte: usize,
    begv: usize,
    zv_byte: usize,
    zv: usize,
) -> BufferEditState {
    BufferEditState::new(
        TextPositionAnchor::from_usize(pt, pt_byte),
        TextPositionAnchor::from_usize(begv, begv_byte),
        TextPositionAnchor::from_usize(zv, zv_byte),
    )
}

fn replace_state(old: BufferEditState) -> BufferEditState {
    replace_state_after_edit(
        old,
        TextReplacement::new(
            TextEditRange::from_usize(20, 36, 10, 18),
            crate::buffer::TextExtent::from_usize(3, 5),
        ),
    )
}

fn same_len_edit() -> MeasuredSameLenEdit {
    MeasuredSameLenEdit::new(
        TextEditRange::from_usize(0, 10, 0, 10),
        TextEditRange::from_usize(3, 10, 3, 10),
    )
}

fn insertion() -> TextInsertion {
    TextInsertion::from_usize(20, 10, 3, 5)
}

fn deleted_range() -> TextEditRange {
    TextEditRange::from_usize(20, 36, 10, 18)
}

fn measured_insert_edit() -> MeasuredInsertEdit {
    MeasuredInsertEdit::by_insertion_type(insertion(), InsertMarkerPlacement::AfterMarkers)
}

fn measured_delete_edit() -> MeasuredDeleteEdit {
    MeasuredDeleteEdit::new(deleted_range())
}

fn register_marker_for_test(
    buf: &mut Buffer,
    pos: EmacsBytePos,
    insertion_type: InsertionType,
) -> Value {
    let marker_value = Value::make_marker(neovm_value::heap_types::LispMarker::new(
        neovm_value::heap_types::MarkerBuffer::attached(buf.id),
        CharPos0::new(0),
        EmacsBytePos::new(0),
        insertion_type == InsertionType::After,
        true,
    ));
    let marker_ptr = marker_value
        .as_veclike_ptr()
        .expect("freshly allocated marker should have a veclike ptr")
        as *mut neovm_value::tagged::header::MarkerObj;
    // SAFETY: `marker_value` was just allocated and roots `marker_ptr`.
    unsafe {
        buf.register_marker_at_emacs_byte_pos(marker_ptr, pos, insertion_type);
    }
    marker_value
}

fn marker_anchor_for_test(marker: &Value) -> TextPositionAnchor {
    let marker_ptr = marker
        .as_veclike_ptr()
        .expect("marker should have a veclike ptr")
        as *const neovm_value::tagged::header::MarkerObj;
    // SAFETY: `marker` roots `marker_ptr` for the duration of this read.
    let data = unsafe { &(*marker_ptr).data };
    TextPositionAnchor::new(data.charpos, data.bytepos)
}

#[test]
fn measured_delete_collapses_reinterpreted_endpoint_to_start() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer("coding-probe-endpoint");
    buffers.insert_into_buffer(id, "é").unwrap();
    buffers
        .goto_buffer_emacs_byte_pos(id, EmacsBytePos::new(2))
        .unwrap();

    // Production builds the raw probe state through RawUnibyteCodingProbeGuard,
    // keeping Z coherent with point and restriction.
    let guard = crate::buffer::RawUnibyteCodingProbeGuard::enter(&mut buffers, id).unwrap();
    let buffer = guard.get(id).unwrap();
    let before = buffer.edit_state();
    let coherent_range = buffer
        .text
        .edit_range_for_emacs_byte_range(buffer.full_emacs_byte_range());
    assert_eq!(before, state(2, 1, 0, 0, 2, 1));
    assert_eq!(
        coherent_range.end_anchor(),
        TextPositionAnchor::from_usize(1, 2)
    );
    assert_eq!(
        MeasuredDeleteEdit::new(coherent_range)
            .state_after(before, DeleteSideEffectPolicy::current_buffer()),
        state(0, 0, 0, 0, 0, 0)
    );

    // Even if a caller supplies an incoherent deleted range with the same byte
    // end (char 2, byte 2), collapsing `(start, end]` directly to `start` does
    // not underflow checked subtraction.
    let reinterpreted_range = TextEditRange::from_usize(0, 2, 0, 2);
    assert_eq!(
        MeasuredDeleteEdit::new(reinterpreted_range)
            .state_after(before, DeleteSideEffectPolicy::current_buffer()),
        state(0, 0, 0, 0, 0, 0)
    );
    drop(guard);
    assert!(buffers.get(id).unwrap().get_multibyte());
}

#[test]
fn delete_buffer_range_collapses_reinterpreted_endpoint_marker_to_start() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer("coding-probe-delete-marker");
    buffers.insert_into_buffer(id, "é").unwrap();
    let marker = register_marker_for_test(
        buffers.get_mut(id).unwrap(),
        EmacsBytePos::new(2),
        InsertionType::Before,
    );
    assert_eq!(
        marker_anchor_for_test(&marker),
        TextPositionAnchor::from_usize(1, 2)
    );

    let mut guard = crate::buffer::RawUnibyteCodingProbeGuard::enter(&mut buffers, id).unwrap();
    let coherent_range = {
        let buffer = guard.get(id).unwrap();
        buffer
            .text
            .edit_range_for_emacs_byte_range(buffer.full_emacs_byte_range())
    };
    guard
        .get(id)
        .unwrap()
        .text
        .adjust_markers_for_delete_range(coherent_range);
    assert_eq!(
        marker_anchor_for_test(&marker),
        TextPositionAnchor::from_usize(0, 0)
    );

    // Also verify the incoherent-endpoint robustness invariant: a marker at
    // (char 1, byte 2) collapses directly to (0, 0) for range (0..2, 0..2).
    let marker2 = register_marker_for_test(
        guard.get_mut(id).unwrap(),
        EmacsBytePos::new(2),
        InsertionType::After,
    );
    guard
        .get(id)
        .unwrap()
        .text
        .adjust_markers_for_delete_range(TextEditRange::from_usize(0, 2, 0, 2));
    assert_eq!(
        marker_anchor_for_test(&marker2),
        TextPositionAnchor::from_usize(0, 0)
    );
    drop(guard);
    assert!(buffers.get(id).unwrap().get_multibyte());
}

#[test]
fn measured_replace_matches_gnu_zv_endpoint_delta_shift() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer("coding-probe-replace-zv");
    buffers.insert_into_buffer(id, "é").unwrap();
    buffers
        .goto_buffer_emacs_byte_pos(id, EmacsBytePos::new(2))
        .unwrap();

    let guard = crate::buffer::RawUnibyteCodingProbeGuard::enter(&mut buffers, id).unwrap();
    let buffer = guard.get(id).unwrap();
    let before = buffer.edit_state();
    let coherent_range = buffer
        .text
        .edit_range_for_emacs_byte_range(buffer.full_emacs_byte_range());
    let new_extent = TextExtent::from_usize(3, 5);
    assert_eq!(before, state(2, 1, 0, 0, 2, 1));
    assert_eq!(
        coherent_range.end_anchor(),
        TextPositionAnchor::from_usize(1, 2)
    );
    assert_eq!(
        replace_state_after_edit(before, TextReplacement::new(coherent_range, new_extent)),
        state(5, 3, 0, 0, 5, 3)
    );

    // Match GNU `replace_range` (`insdel.c:1674`/`1679-1683`): for an
    // incoherent zv (1, 2) with old_range (0..2, 0..2) and new_extent (3, 5),
    // point lands at (3, 5) while zv shifts by (+1, +3) to (2, 5).
    let incoherent_range = TextEditRange::from_usize(0, 2, 0, 2);
    assert_eq!(
        replace_state_after_edit(before, TextReplacement::new(incoherent_range, new_extent)),
        state(5, 3, 0, 0, 5, 2)
    );
    drop(guard);
    assert!(buffers.get(id).unwrap().get_multibyte());
}

#[test]
fn replace_buffer_range_matches_gnu_endpoint_marker_delta_shift() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer("coding-probe-replace-marker");
    buffers.insert_into_buffer(id, "é").unwrap();
    let marker_coherent = register_marker_for_test(
        buffers.get_mut(id).unwrap(),
        EmacsBytePos::new(2),
        InsertionType::Before,
    );
    assert_eq!(
        marker_anchor_for_test(&marker_coherent),
        TextPositionAnchor::from_usize(1, 2)
    );

    let mut guard = crate::buffer::RawUnibyteCodingProbeGuard::enter(&mut buffers, id).unwrap();
    let coherent_range = {
        let buffer = guard.get(id).unwrap();
        buffer
            .text
            .edit_range_for_emacs_byte_range(buffer.full_emacs_byte_range())
    };
    guard
        .get(id)
        .unwrap()
        .text
        .adjust_markers_for_replace_range(coherent_range, TextExtent::from_usize(3, 5));
    assert_eq!(
        marker_anchor_for_test(&marker_coherent),
        TextPositionAnchor::from_usize(3, 5)
    );

    // Match GNU `adjust_markers_for_replace` (`insdel.c:367-371`): a marker at
    // bytepos >= prev_to_byte shifts by `(diff_chars, diff_bytes)`, so an
    // incoherent marker (char 1, byte 2) with old_range (0..2, 0..2) and
    // new_extent (3, 5) shifts by (+1, +3) to (2, 5).
    let marker_incoherent = register_marker_for_test(
        guard.get_mut(id).unwrap(),
        EmacsBytePos::new(2),
        InsertionType::Before,
    );
    guard
        .get(id)
        .unwrap()
        .text
        .adjust_markers_for_replace_range(
            TextEditRange::from_usize(0, 2, 0, 2),
            TextExtent::from_usize(3, 5),
        );
    assert_eq!(
        marker_anchor_for_test(&marker_incoherent),
        TextPositionAnchor::from_usize(2, 5)
    );
    drop(guard);
    assert!(buffers.get(id).unwrap().get_multibyte());
}

#[test]
fn raw_multibyte_slot_flip_preserves_unified_z_and_buffer_size() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let mb_slot = crate::buffer::buffer::BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS.index();

    // Non-empty single multibyte char ("é": 2 bytes, 1 char).
    let id = buffers.create_buffer("raw-multibyte-flip-single");
    buffers.insert_into_buffer(id, "é").unwrap();
    buffers
        .goto_buffer_emacs_byte_pos(id, EmacsBytePos::new(2))
        .unwrap();
    {
        let guard = crate::buffer::RawUnibyteCodingProbeGuard::enter(&mut buffers, id).unwrap();
        let buf = guard.get(id).unwrap();
        assert!(!buf.get_multibyte());
        // Direct slot storage (used by neovm-eval fast paths) must also observe nil.
        assert_eq!(buf.slots()[mb_slot], Value::NIL);
        assert_eq!(
            buf.get_buffer_local("enable-multibyte-characters"),
            Some(Value::NIL)
        );
        // buffer-size == Z - BEG == point-max - 1 (unified Z).
        assert_eq!(buf.total_char_len().get(), 1);
        assert_eq!(buf.point_max_lisp_char_pos().as_i64(), 2);
        assert_eq!(
            buf.total_char_len().get() as i64,
            buf.point_max_lisp_char_pos().as_i64() - buf.point_min_lisp_char_pos().as_i64()
        );
        assert_eq!(
            buf.char_pos_to_emacs_byte_pos_clamped(buf.point_max_char_pos())
                .to_lisp_byte_pos()
                .as_i64(),
            3
        );
        assert_eq!(
            buf.char_after_emacs_byte_pos(EmacsBytePos::new(0)),
            Some('\u{c3}'.into())
        );
    }
    // Dropping the guard automatically restores enable-multibyte-characters.
    {
        let buf = buffers.get(id).unwrap();
        assert!(buf.get_multibyte());
        assert_eq!(buf.slots()[mb_slot], Value::T);
        assert_eq!(
            buf.get_buffer_local("enable-multibyte-characters"),
            Some(Value::T)
        );
    }

    // Two-char multibyte buffer ("éa": 3 bytes, 2 chars).
    let id2 = buffers.create_buffer("raw-multibyte-flip-two");
    buffers.insert_into_buffer(id2, "éa").unwrap();
    {
        let guard = crate::buffer::RawUnibyteCodingProbeGuard::enter(&mut buffers, id2).unwrap();
        let buf = guard.get(id2).unwrap();
        assert!(!buf.get_multibyte());
        assert_eq!(buf.slots()[mb_slot], Value::NIL);
        assert_eq!(buf.total_char_len().get(), 2);
        assert_eq!(buf.point_max_lisp_char_pos().as_i64(), 3);
        assert_eq!(
            buf.char_pos_to_emacs_byte_pos_clamped(buf.point_max_char_pos())
                .to_lisp_byte_pos()
                .as_i64(),
            4
        );
        assert_eq!(
            buf.char_after_emacs_byte_pos(EmacsBytePos::new(0)),
            Some('\u{c3}'.into())
        );
        assert_eq!(
            buf.char_after_emacs_byte_pos(EmacsBytePos::new(2)),
            Some('a'.into())
        );
    }
    assert!(buffers.get(id2).unwrap().get_multibyte());
    assert_eq!(buffers.get(id2).unwrap().slots()[mb_slot], Value::T);

    // Empty buffer updates both the text backend and the slot with Z == BEG,
    // and dropping the guard restores both when the buffer remains empty.
    let empty_id = buffers.create_buffer("raw-multibyte-flip-empty");
    {
        let guard =
            crate::buffer::RawUnibyteCodingProbeGuard::enter(&mut buffers, empty_id).unwrap();
        let buf = guard.get(empty_id).unwrap();
        assert!(!buf.get_multibyte());
        assert_eq!(buf.slots()[mb_slot], Value::NIL);
        assert!(!buf.text.is_multibyte());
        assert_eq!(buf.total_char_len().get(), 0);
        assert_eq!(buf.point_max_lisp_char_pos().as_i64(), 1);
    }
    {
        let buf = buffers.get(empty_id).unwrap();
        assert!(buf.get_multibyte());
        assert_eq!(buf.slots()[mb_slot], Value::T);
        assert!(buf.text.is_multibyte());
    }
}

#[test]
fn raw_unibyte_probe_insertion_matches_gnu_accounting_across_backends() {
    crate::test_utils::init_test_tracing();
    let mb_slot = crate::buffer::buffer::BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS.index();
    for backend in [
        crate::buffer::BufferTextBackendKind::GapBuffer,
        crate::buffer::BufferTextBackendKind::Rope,
        crate::buffer::BufferTextBackendKind::PieceTree,
    ] {
        let mut buffers = BufferManager::new();
        buffers.set_default_text_backend_kind(backend.implemented().unwrap());
        let id = buffers.create_buffer(&format!("raw-probe-insert-{backend:?}"));
        buffers.insert_into_buffer(id, "é").unwrap();
        buffers
            .goto_buffer_emacs_byte_pos(id, EmacsBytePos::new(2))
            .unwrap();

        let mut guard = crate::buffer::RawUnibyteCodingProbeGuard::enter(&mut buffers, id).unwrap();
        let raw_payload = neovm_value::heap_types::LispString::from_unibyte(vec![0xC3, 0xA9]);
        guard
            .insert_lisp_string_into_buffer_for_fixture(id, &raw_payload)
            .unwrap();
        {
            let buf = guard.get(id).unwrap();
            assert!(!buf.get_multibyte());
            assert_eq!(buf.slots()[mb_slot], Value::NIL);
            // GNU insert_1_both adds (2 chars, 2 bytes) -> Z=4, Z_BYTE=5.
            assert_eq!(buf.total_char_len().get(), 3, "backend {backend:?}");
            assert_eq!(buf.total_emacs_byte_len().get(), 4, "backend {backend:?}");
            assert_eq!(buf.point_lisp_char_pos().as_i64(), 4, "backend {backend:?}");
            assert_eq!(
                buf.point_max_lisp_char_pos().as_i64(),
                4,
                "backend {backend:?}"
            );
            assert_eq!(
                buf.char_pos_to_emacs_byte_pos_clamped(buf.point_max_char_pos())
                    .to_lisp_byte_pos()
                    .as_i64(),
                5,
                "backend {backend:?}"
            );
            assert_eq!(
                buf.dump_text_bytes(),
                vec![0xC3, 0xA9, 0xC3, 0xA9],
                "backend {backend:?}"
            );
        }

        let full_range = guard.get(id).unwrap().full_emacs_byte_range();
        guard
            .delete_buffer_emacs_byte_range(id, full_range)
            .unwrap();
        guard.restore();
        let buf = buffers.get(id).unwrap();
        assert!(buf.get_multibyte(), "backend {backend:?}");
        assert_eq!(buf.slots()[mb_slot], Value::T, "backend {backend:?}");
        assert!(buf.text.is_multibyte(), "backend {backend:?}");
        assert_eq!(buf.total_char_len().get(), 0, "backend {backend:?}");
        assert_eq!(buf.total_emacs_byte_len().get(), 0, "backend {backend:?}");
    }
}

fn measured_replace_edit() -> MeasuredReplaceEdit {
    MeasuredReplaceEdit::new(TextReplacement::new(
        deleted_range(),
        TextExtent::from_usize(3, 5),
    ))
}

fn state_policy_for_shared_sibling(edit: SharedTextEditMetadata) -> SharedTextEditStatePolicy {
    edit.state_policy_for_shared_sibling(|| SharedBufferStateUpdate::RefreshFromStateMarkers)
}

#[test]
fn shared_edit_metadata_derives_sibling_state_policy() {
    assert_eq!(
        state_policy_for_shared_sibling(SharedTextEditMetadata::Insert(measured_insert_edit())),
        SharedTextEditStatePolicy::StateFields(SharedBufferStateUpdate::RefreshFromStateMarkers)
    );
    assert_eq!(
        state_policy_for_shared_sibling(SharedTextEditMetadata::Delete(measured_delete_edit())),
        SharedTextEditStatePolicy::StateFields(SharedBufferStateUpdate::RefreshFromStateMarkers)
    );
    assert_eq!(
        state_policy_for_shared_sibling(SharedTextEditMetadata::Replace(measured_replace_edit())),
        SharedTextEditStatePolicy::StateFields(SharedBufferStateUpdate::RefreshFromStateMarkers)
    );
    assert_eq!(
        state_policy_for_shared_sibling(SharedTextEditMetadata::Transposition {
            edit: same_len_edit(),
            transposition: TextTransposition::from_usize(2, 5, 1, 3, 8, 10, 5, 7),
            anchor_policy: TranspositionAnchorPolicy::FollowText,
            modified_state: SameLenModifiedStatePolicy::PreserveUnmodifiedIfClean,
        }),
        SharedTextEditStatePolicy::StateFields(SharedBufferStateUpdate::RefreshFromStateMarkers)
    );
    assert_eq!(
        state_policy_for_shared_sibling(SharedTextEditMetadata::SameLen {
            edit: same_len_edit(),
            modified_state: SameLenModifiedStatePolicy::PreserveUnmodifiedIfClean,
        }),
        SharedTextEditStatePolicy::NoStateFields
    );
}

#[test]
fn insert_state_current_buffer_advances_point_at_insert_and_zv() {
    assert_eq!(
        insert_state_after_edit(
            state(20, 10, 0, 0, 60, 42),
            insertion(),
            InsertSideEffectPolicy::current_buffer(),
        ),
        state(25, 13, 0, 0, 65, 45)
    );
}

#[test]
fn insert_state_shared_buffer_keeps_point_at_insert_and_shifts_begv_after_insert() {
    assert_eq!(
        insert_state_after_edit(
            state(20, 10, 28, 14, 60, 42),
            insertion(),
            InsertSideEffectPolicy::shared_buffer(SharedBufferStateUpdate::UpdateFields),
        ),
        state(20, 10, 33, 17, 65, 45)
    );
}

#[test]
fn insert_state_shifts_zv_at_insert_position() {
    assert_eq!(
        insert_state_after_edit(
            state(0, 0, 0, 0, 20, 10),
            insertion(),
            InsertSideEffectPolicy::shared_buffer(SharedBufferStateUpdate::UpdateFields),
        ),
        state(0, 0, 0, 0, 25, 13)
    );
}

#[test]
fn delete_state_current_buffer_maps_point_inside_range_to_deleted_start() {
    assert_eq!(
        delete_state_after_edit(
            state(28, 14, 0, 0, 60, 42),
            deleted_range(),
            DeleteSideEffectPolicy::current_buffer(),
        ),
        state(20, 10, 0, 0, 44, 34)
    );
}

#[test]
fn delete_state_keeps_point_at_deleted_start() {
    assert_eq!(
        delete_state_after_edit(
            state(20, 10, 0, 0, 60, 42),
            deleted_range(),
            DeleteSideEffectPolicy::current_buffer(),
        ),
        state(20, 10, 0, 0, 44, 34)
    );
}

#[test]
fn delete_state_shared_buffer_shifts_point_begv_and_zv() {
    assert_eq!(
        delete_state_after_edit(
            state(44, 24, 28, 14, 60, 42),
            deleted_range(),
            DeleteSideEffectPolicy::shared_buffer(SharedBufferStateUpdate::UpdateFields),
        ),
        state(28, 16, 20, 10, 44, 34)
    );
}

#[test]
fn insert_and_delete_state_skip_update_when_policy_disables_state_fields() {
    let original = state(44, 24, 28, 14, 60, 42);

    assert_eq!(
        insert_state_after_edit(
            original,
            insertion(),
            InsertSideEffectPolicy::shared_buffer(SharedBufferStateUpdate::RefreshFromStateMarkers,),
        ),
        original
    );
    assert_eq!(
        delete_state_after_edit(
            original,
            deleted_range(),
            DeleteSideEffectPolicy::shared_buffer(SharedBufferStateUpdate::RefreshFromStateMarkers,),
        ),
        original
    );
}

#[test]
fn replace_state_maps_point_inside_deleted_range_to_replacement_end() {
    assert_eq!(
        replace_state(state(28, 14, 0, 0, 60, 42)),
        state(25, 13, 0, 0, 49, 37)
    );
}

#[test]
fn replace_state_keeps_point_at_deleted_start() {
    assert_eq!(
        replace_state(state(20, 10, 0, 0, 60, 42)),
        state(20, 10, 0, 0, 49, 37)
    );
}

#[test]
fn replace_state_maps_point_at_deleted_end_to_replacement_end() {
    assert_eq!(
        replace_state(state(36, 18, 0, 0, 60, 42)),
        state(25, 13, 0, 0, 49, 37)
    );
}

#[test]
fn replace_state_shifts_point_after_deleted_range_by_extent_delta() {
    assert_eq!(
        replace_state(state(44, 24, 0, 0, 60, 42)),
        state(33, 19, 0, 0, 49, 37)
    );
}

#[test]
fn replace_state_clamps_begv_inside_deleted_range_to_deleted_start() {
    assert_eq!(
        replace_state(state(0, 0, 28, 14, 60, 42)),
        state(0, 0, 20, 10, 49, 37)
    );
}

#[test]
fn replace_state_maps_begv_at_deleted_end_to_deleted_start() {
    assert_eq!(
        replace_state(state(0, 0, 36, 18, 60, 42)),
        state(0, 0, 20, 10, 49, 37)
    );
}

#[test]
fn replace_state_maps_zv_inside_deleted_range_to_replacement_end() {
    assert_eq!(
        replace_state(state(0, 0, 0, 0, 28, 14)),
        state(0, 0, 0, 0, 25, 13)
    );
}

#[test]
fn modification_tick_delta_is_logarithmic_and_never_zero() {
    assert_eq!(modification_tick_delta(CharLen::new(0)), 1);
    assert_eq!(modification_tick_delta(CharLen::new(1)), 1);
    assert_eq!(modification_tick_delta(CharLen::new(2)), 2);
    assert_eq!(modification_tick_delta(CharLen::new(3)), 2);
    assert_eq!(modification_tick_delta(CharLen::new(4)), 3);
    assert_eq!(modification_tick_delta(CharLen::new(8)), 4);
}

#[test]
fn same_len_edit_keeps_storage_and_modified_ranges_separate() {
    let edit = same_len_edit();

    assert_eq!(
        edit.storage_range(),
        TextEditRange::from_usize(0, 10, 0, 10)
    );
    assert_eq!(
        edit.modified_range(),
        TextEditRange::from_usize(3, 10, 3, 10)
    );
    assert_eq!(edit.changed_chars(), CharLen::new(7));
}

#[test]
fn same_len_substitution_plan_records_per_character_multibyte_ranges() {
    let range = TextEditRange::from_usize(0, "a日本日".len(), 0, 4);
    let plan = SameLenSubstitutionPlan::new(
        range,
        "a日本日".as_bytes(),
        true,
        '日' as u32,
        "本".as_bytes(),
    )
    .expect("matching chars should produce a substitution plan");

    assert_eq!(plan.replacement_bytes(), "a本本本".as_bytes());
    assert_eq!(
        plan.changed_ranges(),
        &[
            TextEditRange::from_usize(1, 4, 1, 2),
            TextEditRange::from_usize(7, 10, 3, 4),
        ]
    );
    assert_eq!(
        plan.first_to_last_changed_range(),
        TextEditRange::from_usize(1, 10, 1, 4)
    );
    assert_eq!(
        plan.replacement_for_range(range, true),
        TextReplacement::new(range, TextExtent::from_usize(4, "a本本本".len()))
    );
}

#[test]
fn same_len_substitution_plan_records_unibyte_ranges_and_rejects_non_bytes() {
    let range = TextEditRange::from_usize(20, 25, 10, 15);
    let plan = SameLenSubstitutionPlan::new(range, b"ababa", false, b'a' as u32, b"z")
        .expect("matching unibyte chars should produce a substitution plan");

    assert_eq!(plan.replacement_bytes(), b"zbzbz");
    assert_eq!(
        plan.changed_ranges(),
        &[
            TextEditRange::from_usize(20, 21, 10, 11),
            TextEditRange::from_usize(22, 23, 12, 13),
            TextEditRange::from_usize(24, 25, 14, 15),
        ]
    );
    assert_eq!(
        plan.first_to_last_changed_range(),
        TextEditRange::from_usize(20, 25, 10, 15)
    );
    assert!(SameLenSubstitutionPlan::new(range, b"ababa", false, 0x100, b"z").is_none());
    assert!(SameLenSubstitutionPlan::new(range, b"ababa", false, b'a' as u32, b"zz").is_none());
}

#[test]
fn same_len_substitution_plan_returns_none_without_matches() {
    let range = TextEditRange::from_usize(0, 5, 0, 5);

    assert!(SameLenSubstitutionPlan::new(range, b"abcde", true, b'z' as u32, b"q").is_none());
}

#[test]
fn transposition_storage_plan_swaps_outer_regions_over_full_span() {
    let transposition = TextTransposition::from_usize(2, 5, 1, 3, 8, 10, 5, 7);
    let plan = TranspositionStoragePlan::new(transposition, b"abc", b"XYZ", b"de");
    let span = TextEditRange::from_usize(2, 10, 1, 7);

    assert_eq!(plan.replacement_bytes(), b"deXYZabc");
    assert_eq!(
        plan.replacement(),
        TextReplacement::new(span, span.extent())
    );
    assert_eq!(plan.edit(), MeasuredSameLenEdit::covering(span));
}

fn probe_modification_state(buffer: &Buffer) -> (i64, i64, i64, Value) {
    (
        buffer.modified_tick(),
        buffer.chars_modified_tick(),
        buffer.save_modified_tick(),
        buffer.get_undo_list(),
    )
}

#[test]
fn raw_probe_exposure_keeps_metadata_and_sibling_restrictions() {
    crate::test_utils::init_test_tracing();
    for target_indirect in [false, true] {
        let mut buffers = BufferManager::new();
        assert!(
            buffers
                .expose_empty_unibyte_buffer_bytes(BufferId(u64::MAX), b"x")
                .is_none()
        );
        let id = buffers.create_buffer("raw-probe");
        assert!(
            buffers
                .expose_empty_unibyte_buffer_bytes(id, b"x")
                .is_none()
        );
        buffers.set_buffer_multibyte_flag(id, false).unwrap();
        buffers.get_mut(id).unwrap().set_undo_list(Value::T);
        let indirect = buffers
            .create_indirect_buffer(id, "raw-probe-indirect", false)
            .unwrap();
        let (id, sibling_id) = if target_indirect {
            (indirect, id)
        } else {
            (id, indirect)
        };
        let before = probe_modification_state(buffers.get(id).unwrap());
        let revision = buffers.get(id).unwrap().capture_content_revision();
        let bytes = b"a\0\xff\x80\nz";
        buffers
            .expose_empty_unibyte_buffer_bytes(id, bytes)
            .unwrap();
        let buffer = buffers.get(id).unwrap();
        assert_eq!(buffer.dump_text_bytes(), bytes);
        assert_eq!(buffer.point_char_pos(), CharPos0::ZERO);
        assert_eq!(buffer.point_max_char_pos().get(), bytes.len());
        assert_eq!(probe_modification_state(buffer), before);
        assert!(!revision.matches_buffer(buffer));
        let sibling = buffers.get(sibling_id).unwrap();
        assert_eq!(sibling.dump_text_bytes(), bytes);
        assert_eq!(sibling.point_max_char_pos(), CharPos0::ZERO);
        assert_eq!(sibling.point_char_pos(), CharPos0::ZERO);
        assert!(
            buffers
                .expose_empty_unibyte_buffer_bytes(id, b"more")
                .is_none()
        );
        assert_eq!(buffers.get(id).unwrap().dump_text_bytes(), bytes);
    }
}

#[test]
fn native_cleanup_preserves_callback_metadata_even_on_panic_but_advances_content_revision() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer("raw-probe-cleanup");
    buffers.set_buffer_multibyte_flag(id, false).unwrap();
    buffers.get_mut(id).unwrap().set_undo_list(Value::T);
    let base = id;
    let id = buffers
        .create_indirect_buffer(base, "raw-probe-cleanup-indirect", false)
        .unwrap();
    buffers.get_mut(base).unwrap().autosave_modified_tick = 30;
    buffers.get_mut(id).unwrap().autosave_modified_tick = 40;
    buffers
        .expose_empty_unibyte_buffer_bytes(id, b"raw\xff")
        .unwrap();
    buffers.set_buffer_modified_flag(id, true).unwrap();
    let before = probe_modification_state(buffers.get(id).unwrap());
    let revision = buffers.get(id).unwrap().capture_content_revision();
    let range = buffers.get(id).unwrap().full_emacs_byte_range();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        buffers.with_preserved_modification_state(id, |buffers| {
            buffers.delete_buffer_emacs_byte_range(id, range).unwrap();
            panic!("native bookkeeping panic");
        });
    }));
    assert!(result.is_err());
    let buffer = buffers.get(id).unwrap();
    assert!(buffer.is_text_empty());
    assert!(buffer.is_modified());
    assert_eq!(probe_modification_state(buffer), before);
    assert!(!revision.matches_buffer(buffer));
    assert_eq!(buffers.get(base).unwrap().autosave_modified_tick, 30);
    assert_eq!(buffers.get(id).unwrap().autosave_modified_tick, 40);
}

#[test]
fn content_revision_ignores_properties_and_rejects_swapped_text_owners() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer("content-revision");
    buffers.insert_into_buffer(id, "A").unwrap();
    let revision = buffers.get(id).unwrap().capture_content_revision();
    buffers
        .set_buffer_text_properties_in_emacs_byte_range(
            id,
            EmacsByteRange::new(EmacsBytePos::ZERO, EmacsBytePos::new(1)),
            vec![(Value::symbol("fontified"), Value::T)],
        )
        .unwrap();
    assert!(revision.matches_buffer(buffers.get(id).unwrap()));
    let other = buffers.create_buffer("content-revision-donor");
    buffers.insert_into_buffer(other, "B").unwrap();
    buffers.swap_buffer_text(id, other).unwrap();
    assert!(!revision.matches_buffer(buffers.get(id).unwrap()));
}

#[test]
fn physical_edit_lease_validates_live_geometry_and_cancellation() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer(" *physical-edit-lease-validation*");
    buffers
        .get_mut(id)
        .expect("live buffer")
        .set_multibyte_value(true);
    buffers
        .insert_lisp_string_into_buffer_for_fixture(id, &LispString::from_utf8("aé€"))
        .expect("seed multibyte text");
    for (start, end) in [(2, 1), (0, 4), (4, 4)] {
        assert!(
            buffers
                .prepare_buffer_edit(
                    id,
                    crate::buffer::CharRange::new(CharPos0::new(start), CharPos0::new(end),)
                )
                .is_none()
        );
    }
    let dead = buffers.create_buffer(" *physical-edit-lease-dead*");
    assert!(buffers.kill_buffer(dead));
    assert!(
        buffers
            .prepare_buffer_edit(
                dead,
                crate::buffer::CharRange::new(CharPos0::ZERO, CharPos0::ZERO,)
            )
            .is_none()
    );
    // The physical boundary is independent of command-specific narrowing.
    buffers
        .narrow_buffer_to_emacs_byte_range(
            id,
            EmacsByteRange::new(EmacsBytePos::new(1), EmacsBytePos::new(3)),
        )
        .expect("narrow to é");
    {
        let lease = buffers
            .prepare_buffer_edit(
                id,
                crate::buffer::CharRange::new(CharPos0::new(1), CharPos0::new(3)),
            )
            .expect("valid live physical range");
        assert_eq!(lease.buffer_id(), id);
        assert_eq!(
            lease.range().char_range(),
            crate::buffer::CharRange::new(CharPos0::new(1), CharPos0::new(3),)
        );
        assert_eq!(
            lease.range().byte_range(),
            EmacsByteRange::new(EmacsBytePos::new(1), EmacsBytePos::new(6),)
        );
        // Dropping an unconsumed lease cancels without callbacks or edits.
    }
    let buffer = buffers.get(id).expect("live buffer");
    assert_eq!(
        buffer.buffer_substring_range(buffer.full_emacs_byte_range()),
        "aé€"
    );
    assert_eq!(
        buffer.accessible_emacs_byte_range(),
        EmacsByteRange::new(EmacsBytePos::new(1), EmacsBytePos::new(3),)
    );
}

#[test]
fn physical_edit_lease_consumes_typed_multibyte_mutations() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer(" *physical-edit-lease-mutations*");
    buffers
        .get_mut(id)
        .expect("live buffer")
        .set_multibyte_value(true);
    buffers
        .insert_lisp_string_into_buffer_for_fixture(id, &LispString::from_utf8("aé€"))
        .expect("seed multibyte text");
    let extracted = buffers
        .prepare_buffer_edit(
            id,
            crate::buffer::CharRange::new(CharPos0::new(1), CharPos0::new(2)),
        )
        .expect("live extract lease")
        .delete_and_extract()
        .expect("extracted é");
    assert_eq!(extracted.as_bytes(), "é".as_bytes());
    assert!(extracted.is_multibyte());
    assert_eq!(buffers.get(id).expect("live buffer").buffer_string(), "a€");
    let extent = buffers
        .prepare_buffer_edit(
            id,
            crate::buffer::CharRange::new(CharPos0::new(1), CharPos0::new(2)),
        )
        .expect("live replace lease")
        .replace(
            &LispString::from_utf8("λq"),
            ReplacementProperties::FromText,
        )
        .expect("replaced €");
    assert_eq!(
        extent,
        TextExtent::new(CharLen::new(2), EmacsByteLen::new(3))
    );
    assert_eq!(buffers.get(id).expect("live buffer").buffer_string(), "aλq");
    assert_eq!(
        buffers
            .prepare_buffer_edit(
                id,
                crate::buffer::CharRange::new(CharPos0::ZERO, CharPos0::new(1),)
            )
            .expect("live delete lease")
            .delete(),
        Ok(())
    );
    assert_eq!(buffers.get(id).expect("live buffer").buffer_string(), "λq");
}

#[test]
fn physical_edit_lease_empty_operations_preserve_legacy_results() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let id = buffers.create_buffer(" *physical-edit-lease-empty*");
    let empty = crate::buffer::CharRange::new(CharPos0::ZERO, CharPos0::ZERO);
    assert_eq!(
        buffers
            .prepare_buffer_edit(id, empty)
            .expect("empty lease")
            .delete(),
        Ok(())
    );
    assert!(
        buffers
            .prepare_buffer_edit(id, empty)
            .expect("empty lease")
            .delete_and_extract()
            .is_none()
    );
    assert_eq!(
        buffers
            .prepare_buffer_edit(id, empty)
            .expect("empty lease")
            .replace(
                &LispString::from_unibyte(Vec::new()),
                ReplacementProperties::FromText
            ),
        Some(TextExtent::ZERO)
    );
    assert_eq!(buffers.delete_buffer_char_range(id, empty), Some(()));
    assert_eq!(
        buffers.replace_buffer_emacs_byte_range_lisp_string(
            id,
            EmacsByteRange::new(EmacsBytePos::ZERO, EmacsBytePos::ZERO),
            &LispString::from_unibyte(Vec::new())
        ),
        Some(())
    );
}
