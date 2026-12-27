use super::*;

#[doc(hidden)]
pub use crate::buffer::text::ImplementedBufferTextBackendKind;

use crate::buffer::CharRange;

#[test]
fn buffer_id_equality() {
    crate::test_utils::init_test_tracing();
    let a = BufferId(1);
    let b = BufferId(1);
    let c = BufferId(2);
    assert_eq!(a, b);
    assert_ne!(a, c);
}

fn buf_with_text(text: &str) -> Buffer {
    buf_with_text_backend(text, BufferTextBackendKind::GapBuffer)
}

fn buf_with_text_backend(text: &str, kind: BufferTextBackendKind) -> Buffer {
    let implemented_kind = require_implemented_kind(kind);
    let mut buf = Buffer::new_with_text_backend_kind(
        BufferId(1),
        Value::string("test"),
        implemented_kind,
        crate::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
    );
    buf.insert(text);
    buf.widen();
    buf.goto_emacs_byte_pos(crate::buffer::EmacsBytePos::new(0));
    buf.set_undo_list(Value::NIL);
    buf.set_modified(false);
    buf
}

fn require_implemented_kind(kind: BufferTextBackendKind) -> ImplementedBufferTextBackendKind {
    kind.implemented()
        .expect("test backend should be implemented")
}

fn marker_chain_anchor_for_test(buf: &Buffer, marker: &Value) -> Option<TextPositionAnchor> {
    marker_chain_lookup_for_test(buf, marker)
        .map(|(byte_pos, char_pos, _)| marker_position_anchor(byte_pos, char_pos))
}

fn implemented_text_backends() -> impl Iterator<Item = BufferTextBackendKind> {
    BufferTextBackendKind::implemented_variants()
}

fn manager_with_text_backend(kind: BufferTextBackendKind) -> BufferManager {
    let implemented_kind = require_implemented_kind(kind);
    let mut mgr = BufferManager::new();
    mgr.set_default_text_backend_kind(implemented_kind);
    if let Some(id) = mgr.current_buffer_id() {
        mgr.get_mut(id)
            .expect("scratch buffer")
            .convert_text_backend_kind(implemented_kind);
    }
    mgr
}

fn byte_pos_for_char(buf: &Buffer, char_pos: usize) -> usize {
    buf.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(char_pos))
        .get()
}

fn marker_chain_lookup_for_test(
    buf: &Buffer,
    marker: &Value,
) -> Option<(usize, usize, InsertionType)> {
    // SAFETY: `marker` is the live Value that roots this MarkerObj.
    let marker = unsafe { crate::buffer::MarkerRef::from_value(marker) }.expect("marker value");
    buf.marker_chain_anchor_lookup(marker)
        .map(|(anchor, insertion_type)| {
            (
                anchor.emacs_byte_pos_usize(),
                anchor.char_pos_usize(),
                insertion_type,
            )
        })
}

/// Test helper: allocate a scratch `MarkerObj` via the tagged heap and
/// register it on `buf` at an Emacs byte position.
fn register_marker_for_test(buf: &mut Buffer, pos: usize, insertion_type: InsertionType) -> Value {
    let marker_value = Value::make_marker(neovm_value::heap_types::LispMarker::new(
        neovm_value::heap_types::MarkerBuffer::attached(buf.id),
        crate::buffer::CharPos0::new(0),
        crate::buffer::EmacsBytePos::new(0),
        insertion_type == InsertionType::After,
        true,
    ));
    let marker_ptr = marker_value
        .as_veclike_ptr()
        .expect("freshly allocated marker should have a veclike ptr")
        as *mut neovm_value::tagged::header::MarkerObj;
    // SAFETY: `marker_value` was just allocated and roots `marker_ptr`.
    unsafe {
        buf.register_marker_at_emacs_byte_pos(marker_ptr, EmacsBytePos::new(pos), insertion_type);
    }
    marker_value
}

fn marker_position_anchor(byte_pos: usize, char_pos: usize) -> TextPositionAnchor {
    TextPositionAnchor::from_usize(char_pos, byte_pos)
}

#[cfg(test)]
#[path = "fixnum_positions_test.rs"]
mod fixnum_positions_test;

#[path = "gnu_beg_unchanged_test.rs"]
mod gnu_beg_unchanged_test;

#[cfg(test)]
#[path = "transpose_anchor_test.rs"]
mod transpose_anchor_test;

#[cfg(test)]
#[path = "foreign_marker_probe_test.rs"]
mod foreign_marker_probe_test;

/// GNU `compute_stop_pos`'s delimiter scan must report the delimiter's logical
/// buffer position even when the scan range straddles the gap buffer's hole.
/// `for_each_emacs_byte_range_chunk` yields two slices for such a range --
/// `[start..gap_start)` and then `[gap_end..end)` -- so the reported position
/// is the running logical offset plus the in-chunk index, not
/// `range.start() + index`.
#[test]
fn composition_delimiter_scan_offsets_chunks_across_the_gap() {
    crate::test_utils::init_test_tracing();
    let mut buf = buf_with_text(&format!("{}\n", "a".repeat(200)));
    // Move the gap into the scanned range: point at emacs byte 50 and insert
    // one character, which leaves the gap immediately after the insertion.
    // Redisplay does this on every edit, so the straddle is the normal case
    // for a hook stop near edited text.
    buf.goto_emacs_byte_pos(crate::buffer::EmacsBytePos::new(50));
    buf.insert("x");
    assert_eq!(buf.total_emacs_byte_len().get(), 202);
    assert_eq!(
        buf.first_composition_delimiter_emacs_byte(
            crate::buffer::EmacsBytePos::new(40),
            crate::buffer::EmacsBytePos::new(210),
        ),
        Some(crate::buffer::EmacsBytePos::new(201)),
        "the newline at emacs byte 201 is in the chunk after the gap"
    );
}

#[test]
fn long_line_refresh_ignores_text_property_only_writes() {
    crate::test_utils::init_test_tracing();
    let mut buf = buf_with_text(&"short commit line\n".repeat(100));
    let before = super::LONG_LINE_FULL_SCANS.load(std::sync::atomic::Ordering::Relaxed);
    assert!(!buf.refresh_long_line_optimizations(1_000));
    let after_initial = super::LONG_LINE_FULL_SCANS.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        after_initial - before,
        1,
        "initial refresh should scan once"
    );
    buf.reset_unchanged_region();
    assert_eq!(buf.unchanged_modified_tick(), buf.modified_tick());

    // 20 text-property writes advance MODIFF by 20 while CHARS_MODIFF stays flat.
    let chars_tick = buf.chars_modified_tick();
    for i in 0..20usize {
        buf.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(i * 18), EmacsBytePos::new(i * 18 + 5)),
            Value::symbol("face"),
            Value::symbol("bold"),
        );
        buf.record_text_property_modification();
    }
    assert_eq!(buf.chars_modified_tick(), chars_tick);
    assert!(buf.modified_tick() >= chars_tick + 20);

    // GNU xdisp.c:20648 gates rescan on CHARS_MODIFF - UNCHANGED_MODIFIED > 8.
    assert!(!buf.refresh_long_line_optimizations(1_000));
    let after_props = super::LONG_LINE_FULL_SCANS.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        after_props, after_initial,
        "text-property-only writes must not trigger a full-buffer long-line rescan"
    );
}

#[test]
fn long_line_refresh_skips_multibyte_byte_to_char_conversion_on_short_lines() {
    crate::test_utils::init_test_tracing();
    // Multibyte lines (~20 bytes each, well below threshold 1000).
    let mut buf = buf_with_text(&"café — commit\n".repeat(500));
    assert_ne!(
        buf.total_char_len().get(),
        buf.total_emacs_byte_len().get(),
        "buffer must be genuinely multibyte"
    );
    let before = crate::buffer::buffer_text::BufferText::multibyte_byte_to_char_calls_for_test();
    assert!(!buf.refresh_long_line_optimizations(1_000));
    let after = crate::buffer::buffer_text::BufferText::multibyte_byte_to_char_calls_for_test();
    assert_eq!(
        after - before,
        0,
        "short lines (byte_len <= threshold) must never call emacs_byte_pos_to_char_pos_multibyte"
    );
    assert!(!buf.long_line_optimizations_p());

    // A multibyte line whose byte length exceeds threshold (600 * 2 = 1200 bytes > 1000)
    // but whose character count does not (600 chars <= 1000) must NOT set the flag.
    let mut mb_below = buf_with_text(&format!("{}\n", "é".repeat(600)));
    assert!(!mb_below.refresh_long_line_optimizations(1_000));
    assert!(!mb_below.long_line_optimizations_p());

    // A multibyte line whose character count exceeds threshold (1100 > 1000) MUST set the flag.
    let mut mb_above = buf_with_text(&format!("{}\n", "é".repeat(1_100)));
    assert!(mb_above.refresh_long_line_optimizations(1_000));
    assert!(mb_above.long_line_optimizations_p());
}

#[test]
fn long_line_refresh_rearms_on_real_character_insert_and_widen() {
    crate::test_utils::init_test_tracing();
    // Case A: after redisplay ack + text-property writes, a real character insertion
    // rejoins CHARS_MODIFF to MODIFF (CHARS_MODIFF - UNCHANGED_MODIFIED > 8) and
    // re-arms the scan immediately.
    let mut buf = buf_with_text(&"short line\n".repeat(50));
    assert!(!buf.refresh_long_line_optimizations(1_000));
    buf.reset_unchanged_region();
    for i in 0..20usize {
        buf.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::new(i * 11), EmacsBytePos::new(i * 11 + 4)),
            Value::symbol("face"),
            Value::symbol("bold"),
        );
        buf.record_text_property_modification();
    }
    assert!(!buf.refresh_long_line_optimizations(1_000));
    buf.goto_emacs_byte_pos(buf.point_max_emacs_byte_pos());
    buf.insert(&"x".repeat(1_200));
    assert!(
        buf.refresh_long_line_optimizations(1_000),
        "real character insertion after text-property writes must re-arm long-line check"
    );
    assert!(buf.long_line_optimizations_p());

    // Case B: > 8 real character insertions with no text-property writes re-arm the check.
    let mut buf2 = buf_with_text(&"short\n".repeat(100));
    assert!(!buf2.refresh_long_line_optimizations(1_000));
    buf2.reset_unchanged_region();
    buf2.goto_emacs_byte_pos(buf2.point_max_emacs_byte_pos());
    for _ in 0..9 {
        buf2.insert(&"y".repeat(150));
    }
    assert!(
        buf2.refresh_long_line_optimizations(1_000),
        "> 8 character insertions must re-arm long-line check"
    );
    assert!(buf2.long_line_optimizations_p());

    // Case C: widening a narrowed buffer (clip_changed, CHARS_MODIFF unchanged) re-arms.
    let mut buf3 = buf_with_text(&format!("short\n{}\n", "z".repeat(1_200)));
    buf3.narrow_to_emacs_byte_range(EmacsByteRange::new(
        EmacsBytePos::new(0),
        EmacsBytePos::new(6),
    ));
    assert!(!buf3.refresh_long_line_optimizations(1_000));
    assert!(!buf3.long_line_optimizations_p());
    buf3.reset_unchanged_region();
    let chars_before_widen = buf3.chars_modified_tick();
    buf3.widen();
    assert_eq!(buf3.chars_modified_tick(), chars_before_widen);
    assert!(
        buf3.refresh_long_line_optimizations(1_000),
        "widening into a long line (clip_changed) must re-arm long-line check"
    );
    assert!(buf3.long_line_optimizations_p());

    // Case D (GNU UNCHANGED_MODIFIED contract): interleaved 1-char edit + 1 prop write
    // per redisplay ack keeps CHARS_MODIFF - UNCHANGED_MODIFIED == 1 <= 8 every frame,
    // so it never rescans even after the line grows past threshold.
    let mut buf4 = buf_with_text(&format!("{}\n", "a".repeat(995)));
    assert!(!buf4.refresh_long_line_optimizations(1_000));
    buf4.reset_unchanged_region();
    let scans_before_interleaved =
        super::LONG_LINE_FULL_SCANS.load(std::sync::atomic::Ordering::Relaxed);
    for _ in 0..15 {
        buf4.goto_emacs_byte_pos(EmacsBytePos::new(0));
        buf4.insert("a");
        buf4.record_text_property_modification();
        assert!(
            !buf4.refresh_long_line_optimizations(1_000),
            "interleaved 1-char edit + 1 prop write per redisplay ack must not rescan"
        );
        buf4.reset_unchanged_region();
    }
    let scans_after_interleaved =
        super::LONG_LINE_FULL_SCANS.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        scans_after_interleaved, scans_before_interleaved,
        "CHARS_MODIFF - UNCHANGED_MODIFIED stayed <= 8 on every frame"
    );
    assert!(!buf4.long_line_optimizations_p());

    // Case E (GNU UNCHANGED_MODIFIED contract): 10 prop writes + 1-char insert before
    // redisplay ack advances CHARS_MODIFF - UNCHANGED_MODIFIED to 11 > 8, so the next
    // refresh scans and observes the 1011-char line.
    for _ in 0..10 {
        buf4.record_text_property_modification();
    }
    buf4.goto_emacs_byte_pos(EmacsBytePos::new(0));
    buf4.insert("a");
    assert!(
        buf4.chars_modified_tick() - buf4.unchanged_modified_tick() > 8,
        "10 prop writes + 1 char insert must advance CHARS_MODIFF - UNCHANGED_MODIFIED > 8"
    );
    assert!(
        buf4.refresh_long_line_optimizations(1_000),
        "prop burst + 1-char insert before redisplay ack must trigger scan matching GNU"
    );
    assert!(buf4.long_line_optimizations_p());
}

#[test]
fn save_restriction_shares_labeled_markers_and_restores_without_rebuilding() {
    crate::test_utils::init_test_tracing();
    let mut mgr = BufferManager::new();
    let id = mgr.create_buffer("saved-labeled-shared");
    mgr.set_current(id);
    let _ = mgr.insert_into_buffer(id, "abcdefgh");
    let full = mgr.full_buffer_emacs_byte_range(id).unwrap();
    let _ = mgr.internal_labeled_narrow_to_emacs_byte_range(id, full, Value::symbol("tag"));

    let chain_before = mgr.get(id).unwrap().marker_chain_ptrs();
    assert_eq!(chain_before.len(), 4, "outermost + labeled marker pairs");
    let saved = mgr
        .save_current_restriction_state()
        .expect("restriction state should save");
    assert_eq!(
        mgr.get(id).unwrap().marker_chain_ptrs(),
        chain_before,
        "labeled_restrictions_save must share the existing markers (GNU Fcopy_sequence), not clone them"
    );

    let visits_before = crate::buffer::buffer_text::marker_unlink_visit_count();
    mgr.restore_saved_restriction_state(saved);
    assert_eq!(
        crate::buffer::buffer_text::marker_unlink_visit_count(),
        visits_before,
        "restoring an unchanged labeled stack must not unlink or rebuild markers"
    );
    assert_eq!(
        mgr.get(id).unwrap().marker_chain_ptrs(),
        chain_before,
        "restoring an unchanged labeled stack must keep the same marker chain"
    );
    assert_eq!(mgr.current_labeled_restriction_bounds(id), Some(full));
}

#[test]
fn labeled_widen_unlinks_outermost_markers_without_saved_owner() {
    crate::test_utils::init_test_tracing();
    let mut mgr = BufferManager::new();
    let id = mgr.create_buffer("labeled-widen-chain");
    mgr.set_current(id);
    let _ = mgr.insert_into_buffer(id, "abcdefgh");
    let _ = mgr.internal_labeled_narrow_to_emacs_byte_range(
        id,
        EmacsByteRange::from_usize(1, 5),
        Value::symbol("tag"),
    );
    assert_eq!(mgr.get(id).unwrap().marker_chain_len(), 4);

    let _ = mgr.internal_labeled_widen(id, &Value::symbol("tag"));
    assert_eq!(
        mgr.get(id).unwrap().marker_chain_len(),
        0,
        "widen_buffer must not hold an extra marker-owner handle across pop"
    );
}

#[test]
fn remove_marker_walks_only_the_owning_buffer_chain() {
    crate::test_utils::init_test_tracing();
    let mut mgr = BufferManager::new();
    let owner = mgr.create_buffer("owner");
    mgr.set_current(owner);
    let empty = EmacsByteRange::from_usize(0, 0);
    for index in 0..8 {
        let aux = mgr.create_buffer(&format!("aux-{index}"));
        // Each labeled restriction owns its marker pair through the
        // labeled_restrictions root map, so these markers are legitimately
        // rooted rather than raw unowned MarkerRefs.
        for _ in 0..15 {
            let _ =
                mgr.internal_labeled_narrow_to_emacs_byte_range(aux, empty, Value::symbol("aux"));
        }
    }
    let _ = mgr.internal_labeled_narrow_to_emacs_byte_range(owner, empty, Value::symbol("owner"));
    let chain = mgr.get(owner).unwrap().marker_chain_ptrs();
    assert_eq!(chain.len(), 4);
    // SAFETY: chain head is a live marker rooted by the owner's labeled
    // restriction stack (which traces its markers as GC roots).
    let marker = unsafe { MarkerRef::new(chain[0]) };

    let before = crate::buffer::buffer_text::marker_unlink_visit_count();
    mgr.remove_marker(marker);
    let visits = crate::buffer::buffer_text::marker_unlink_visit_count() - before;
    assert_eq!(
        visits, 1,
        "remove_marker must visit only the owning buffer's chain (found at head)"
    );
    assert!(!marker.is_chained());
}

#[test]
fn saved_labeled_markers_track_edits_while_temporarily_widened() {
    crate::test_utils::init_test_tracing();
    let mut mgr = BufferManager::new();
    let id = mgr.create_buffer("saved-labeled-edits");
    mgr.set_current(id);
    let _ = mgr.insert_into_buffer(id, "abcdef");
    let _ = mgr.internal_labeled_narrow_to_emacs_byte_range(
        id,
        EmacsByteRange::from_usize(1, 5),
        Value::symbol("tag"),
    );
    let saved = mgr
        .save_current_restriction_state()
        .expect("restriction state should save");

    let _ = mgr.internal_labeled_widen(id, &Value::symbol("tag"));
    let _ = mgr.goto_buffer_emacs_byte_pos(id, EmacsBytePos::new(0));
    let _ = mgr.insert_into_buffer(id, "X");

    mgr.restore_saved_restriction_state(saved);
    assert_eq!(
        mgr.current_labeled_restriction_bounds(id),
        Some(EmacsByteRange::from_usize(2, 6)),
        "shared saved markers must remain chained and move with the insertion"
    );
}

#[test]
fn fast_point_motion_and_char_reads_cover_ascii_multibyte_unibyte_narrow_and_fallbacks() {
    crate::test_utils::init_test_tracing();
    let mut mgr = BufferManager::new();

    // 1. Multibyte buffer with ASCII + 2/3/4-byte UTF-8 characters.
    let id = mgr.create_buffer("fast-move-mb");
    mgr.set_current(id);
    mgr.insert_into_buffer(id, "aé中😀z").unwrap();
    let buf = mgr.current_buffer_mut().unwrap();
    assert_eq!(
        buf.goto_lisp_char_fast(LispCharPos1::new(1)),
        FastPointMoveResult::Moved
    );
    assert_eq!(buf.point_lisp_char_pos(), LispCharPos1::new(1));
    assert_eq!(buf.char_code_after_point(), Some('a' as u32));
    assert_eq!(buf.char_code_before_point(), None);

    let expected_chars = ['a', 'é', '中', '😀', 'z'];
    for (idx, &ch) in expected_chars.iter().enumerate() {
        assert_eq!(buf.char_code_after_point(), Some(ch as u32));
        assert_eq!(
            buf.char_code_after_lisp_char_pos(LispCharPos1::new((idx + 1) as i64)),
            Some(ch as u32)
        );
        assert_eq!(buf.step_point_by_chars_fast(1), FastPointMoveResult::Moved);
        assert_eq!(buf.char_code_before_point(), Some(ch as u32));
    }
    assert_eq!(buf.char_code_after_point(), None);
    // Out-of-bounds forward step must NOT mutate point and must request slow path.
    let at_end = buf.point_anchor();
    assert_eq!(
        buf.step_point_by_chars_fast(1),
        FastPointMoveResult::NeedsSlowPath
    );
    assert_eq!(buf.point_anchor(), at_end);

    // Walk back char-by-char and verify paired (char, byte) anchors stay exact.
    for &ch in expected_chars.iter().rev() {
        assert_eq!(buf.step_point_by_chars_fast(-1), FastPointMoveResult::Moved);
        assert_eq!(buf.char_code_after_point(), Some(ch as u32));
    }
    // Out-of-bounds backward step leaves point untouched.
    let at_beg = buf.point_anchor();
    assert_eq!(
        buf.step_point_by_chars_fast(-1),
        FastPointMoveResult::NeedsSlowPath
    );
    assert_eq!(buf.point_anchor(), at_beg);

    // Narrow to middle 3 chars ("é中😀"): byte range [1, 10).
    buf.narrow_to_emacs_byte_range(EmacsByteRange::from_usize(1, 10));
    assert_eq!(
        buf.goto_lisp_char_fast(LispCharPos1::new(1)),
        FastPointMoveResult::Moved
    );
    assert_eq!(buf.point_lisp_char_pos(), LispCharPos1::new(2));
    assert_eq!(buf.char_code_after_point(), Some('é' as u32));
    assert_eq!(buf.char_code_before_point(), None);
    assert_eq!(
        buf.char_code_after_lisp_char_pos(LispCharPos1::new(1)),
        None
    );
    assert_eq!(
        buf.char_code_after_lisp_char_pos(LispCharPos1::new(5)),
        None
    );
    assert_eq!(buf.step_point_by_chars_fast(2), FastPointMoveResult::Moved);
    assert_eq!(buf.char_code_after_point(), Some('😀' as u32));

    // Presence of text properties forces slow path without mutating point.
    buf.text_props_put_property_in_emacs_byte_range(
        EmacsByteRange::from_usize(1, 3),
        Value::symbol("face"),
        Value::symbol("bold"),
    );
    let saved_anchor = buf.point_anchor();
    assert_eq!(
        buf.step_point_by_chars_fast(-1),
        FastPointMoveResult::NeedsSlowPath
    );
    assert_eq!(
        buf.goto_lisp_char_fast(LispCharPos1::new(2)),
        FastPointMoveResult::NeedsSlowPath
    );
    assert_eq!(buf.point_anchor(), saved_anchor);

    // 2. Unibyte buffer with raw bytes >= 0x80.
    let uni = mgr.create_buffer("fast-move-uni");
    mgr.set_current(uni);
    mgr.get_mut(uni).unwrap().set_multibyte_value(false);
    mgr.get_mut(uni).unwrap().insert_lisp_string(
        &neovm_value::heap_types::LispString::from_unibyte(vec![b'x', 0x80, 0xFF, b'y']),
    );
    let ubuf = mgr.current_buffer_mut().unwrap();
    assert_eq!(
        ubuf.goto_lisp_char_fast(LispCharPos1::new(1)),
        FastPointMoveResult::Moved
    );
    for expected in [b'x' as u32, 0x80, 0xFF, b'y' as u32] {
        assert_eq!(ubuf.char_code_after_point(), Some(expected));
        assert_eq!(ubuf.step_point_by_chars_fast(1), FastPointMoveResult::Moved);
        assert_eq!(ubuf.char_code_before_point(), Some(expected));
    }

    // Overflow displacement (`i64::MIN`) safely declines without mutating point.
    let saved = ubuf.point_anchor();
    assert_eq!(
        ubuf.step_point_by_chars_fast(i64::MIN),
        FastPointMoveResult::NeedsSlowPath
    );
    assert_eq!(ubuf.point_anchor(), saved);

    // 3. Multibyte raw 8-bit bytes (0x3FFF80, 0x3FFFFF) and 5-byte Emacs char (0x3FFF7F).
    let raw_mb = mgr.create_buffer("fast-move-raw-mb");
    mgr.set_current(raw_mb);
    let mut raw_bytes = Vec::new();
    let expected_codes = [b'a' as u32, 0x3FFF80, 0x3FFFFF, 0x3FFF7F, b'z' as u32];
    for &code in &expected_codes {
        let mut enc = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
        let len = neovm_value::emacs_char::char_string(code, &mut enc);
        raw_bytes.extend_from_slice(&enc[..len]);
    }
    mgr.get_mut(raw_mb).unwrap().insert_lisp_string(
        &neovm_value::heap_types::LispString::from_emacs_bytes(raw_bytes),
    );
    let rbuf = mgr.current_buffer_mut().unwrap();
    assert_eq!(
        rbuf.goto_lisp_char_fast(LispCharPos1::new(1)),
        FastPointMoveResult::Moved
    );
    for &code in &expected_codes {
        assert_eq!(rbuf.char_code_after_point(), Some(code));
        assert_eq!(rbuf.step_point_by_chars_fast(1), FastPointMoveResult::Moved);
        assert_eq!(rbuf.char_code_before_point(), Some(code));
    }
    for &code in expected_codes.iter().rev() {
        assert_eq!(rbuf.char_code_before_point(), Some(code));
        assert_eq!(
            rbuf.step_point_by_chars_fast(-1),
            FastPointMoveResult::Moved
        );
        assert_eq!(rbuf.char_code_after_point(), Some(code));
    }

    // Presence of an overlay forces slow path without mutating point.
    let ov = Value::make_overlay(neovm_value::heap_types::OverlayDataInit {
        serial: neovm_value::heap_types::OverlaySerialSource::Mint,
        plist: Value::NIL,
        buffer: Some(raw_mb),
        start: 0,
        end: 1,
        front_advance: false,
        rear_advance: false,
    });
    rbuf.overlays.insert_overlay(ov);
    let saved = rbuf.point_anchor();
    assert_eq!(
        rbuf.step_point_by_chars_fast(1),
        FastPointMoveResult::NeedsSlowPath
    );
    assert_eq!(
        rbuf.goto_lisp_char_fast(LispCharPos1::new(3)),
        FastPointMoveResult::NeedsSlowPath
    );
    assert_eq!(rbuf.point_anchor(), saved);
}

/// GNU `Fkill_buffer` delists a buffer (`src/buffer.c:2093`) while it is
/// still live: name lookup, `buffer-list`, and every reorder skip it, and
/// retirement with an active buffer-list cursor sends the cursor no second
/// removal.
#[test]
fn delisted_for_kill_buffer_is_live_but_off_the_buffer_list() {
    crate::test_utils::init_test_tracing();
    let mut mgr = BufferManager::new();
    let dying = mgr.create_buffer("dying");
    let other = mgr.create_buffer("other");
    let cursor = mgr.buffer_list_cursor();

    mgr.delist_for_kill(&[dying]);
    mgr.delist_for_kill(&[dying]);
    assert_eq!(
        mgr.buffer_listing(dying),
        Some(BufferListing::DelistedForKill)
    );
    assert_eq!(mgr.buffer_listing(other), Some(BufferListing::Listed));
    assert!(mgr.get(dying).is_some());
    assert_eq!(mgr.find_buffer_by_name("dying"), None);
    assert!(!mgr.buffer_list().contains(&dying));
    assert_eq!(mgr.find_live_buffer_in_order(|b| b.id == dying), None);

    // GNU `record_buffer` and `bury-buffer-internal` never re-list it, and
    // the listing tells a frame-list caller to leave it off too.
    assert_eq!(
        mgr.note_buffer_display(dying),
        Some(BufferListing::DelistedForKill)
    );
    assert_eq!(mgr.note_buffer_display(other), Some(BufferListing::Listed));
    assert_eq!(mgr.buffer_list().first(), Some(&other));
    assert!(!mgr.note_buffer_order_tail(dying));
    assert!(!mgr.note_buffer_order_after(dying, other));
    assert!(!mgr.buffer_list().contains(&dying));

    // A second buffer may take the dying one's name.
    let fresh = mgr.create_buffer("dying");
    assert_eq!(mgr.find_buffer_by_name("dying"), Some(fresh));

    assert_eq!(mgr.kill_buffer_collect(dying), Some(vec![dying]));
    assert_eq!(mgr.buffer_listing(dying), None);
    assert_eq!(mgr.note_buffer_display(dying), None);
    assert_eq!(mgr.find_buffer_by_name("dying"), Some(fresh));
    drop(cursor);
}

/// The dumped order is GNU's `Vbuffer_alist`: a live buffer absent from it
/// is reloaded delisted, not appended to the list again.
#[test]
fn from_dump_keeps_a_delisted_buffer_off_the_buffer_list() {
    crate::test_utils::init_test_tracing();
    let mut mgr = BufferManager::new();
    let delisted = mgr.create_buffer("delisted");
    let listed = mgr.create_buffer("listed");
    mgr.delist_for_kill(&[delisted]);

    let restored = BufferManager::from_dump(
        mgr.dump_buffers()
            .map(|(id, buffer)| (id, buffer.clone()))
            .collect(),
        mgr.current_buffer_id(),
        mgr.dump_next_id(),
        Some(mgr.dump_buffer_order()),
        Some(&mgr.buffer_defaults),
        mgr.implemented_default_text_backend_kind(),
        crate::buffer::shared::SavedPointBeforeCommand::new_editor_global(),
    );

    assert_eq!(
        restored.buffer_listing(delisted),
        Some(BufferListing::DelistedForKill)
    );
    assert_eq!(restored.buffer_listing(listed), Some(BufferListing::Listed));
    assert!(!restored.buffer_list().contains(&delisted));
    assert_eq!(restored.find_buffer_by_name("delisted"), None);
}
