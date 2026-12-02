//! GNU's long-line hscroll jump (`src/xdisp.c:25896-25920`).
//!
//! `fast_move_it_horizontally` seats the iterator at the first visible
//! boundary in one step. The work the shortcut removes is the per-character
//! skip, so that is what this test counts.

use super::super::row_lifecycle::{
    LongLineHscrollJump, consume_hscroll_skip_from_position, hscroll_skip_char_steps,
    long_line_hscroll_jump, reset_hscroll_skip_char_steps,
};
use crate::display_row::walk_state::{HorizontalScrollSkipState, HorizontalScrollTruncationTarget};
use crate::display_source::DisplaySourceTextPosition;
use crate::neovm_bridge::LayoutBufferView;
use crate::types::LineWrapMode;
use neovm_core::buffer::{Buffer, BufferId, EmacsBytePos, EmacsByteRange};
use neovm_core::emacs_core::Value;

/// A buffer holding one ASCII line of `len` characters and no newline, with
/// redisplay's long-line flag set as `redisplay_window` would set it.
fn long_ascii_buffer(len: usize) -> Buffer {
    let _runtime = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut buffer = Buffer::new_standalone(BufferId(42), Value::string("*hscroll-jump*"));
    buffer.insert(&"a".repeat(len));
    assert!(
        buffer.refresh_long_line_optimizations(50_000),
        "the test line must set long_line_optimizations_p"
    );
    buffer
}

/// Per-character skip steps one hscrolled truncated row spends with `len`
/// characters skipped.
fn skip_work(len: usize) -> usize {
    let buffer = long_ascii_buffer(len);
    let text_len = buffer.layout_total_emacs_byte_len().get();
    let mut text = Vec::with_capacity(text_len);
    buffer.layout_copy_emacs_byte_range_to(
        EmacsByteRange::new(EmacsBytePos::ZERO, EmacsBytePos::new(text_len)),
        &mut text,
    );
    let mut skip = HorizontalScrollSkipState::new(
        LineWrapMode::Truncate,
        len as i32,
        HorizontalScrollTruncationTarget::FirstVisibleSourceGlyph,
    );
    let mut position = DisplaySourceTextPosition::new(0, 0);
    reset_hscroll_skip_char_steps();
    // The same choice the row renderer makes: jump when GNU would, else
    // consume one character and retry.
    loop {
        match long_line_hscroll_jump(&text, position, &mut skip, &buffer, 0, None) {
            LongLineHscrollJump::Jumped(jumped) => {
                position = jumped;
                break;
            }
            LongLineHscrollJump::NeedsMoreText(_) => {
                panic!("full-line slice must not request more text");
            }
            LongLineHscrollJump::NotApplicable => {}
        }
        let Some(action) = consume_hscroll_skip_from_position(
            &text,
            &mut position,
            &mut skip,
            8,
            &buffer,
            0,
            None,
            None,
        ) else {
            break;
        };
        if action.is_line_break() {
            break;
        }
    }
    assert_eq!(
        position.charpos() as usize,
        len,
        "the jump must land exactly at the hscroll boundary"
    );
    hscroll_skip_char_steps()
}

/// GNU's shortcut replaces the character walk, so the per-character work must
/// not grow with how far the window is hscrolled.
#[test]
fn hscroll_skip_work_is_flat_as_the_line_grows() {
    let short = skip_work(200_000);
    let long = skip_work(400_000);
    assert_eq!(
        long, short,
        "hscroll skip work must not grow with the line: {short} -> {long}"
    );
    assert!(
        short <= 1,
        "the long-line jump must skip the character walk: {short} characters consumed"
    );
}

/// Regression: `auto-composition-mode` is on by default in Emacs and sets a
/// bounded `automatic_composition_capture_end` on long buffers, which caused
/// `buffer_may_collapse_newlines` to disable `long_line_hscroll_jump`. GNU
/// `display_line` (`src/xdisp.c:25906-25922`) still takes
/// `fast_move_it_horizontally` whenever `long_line_optimizations_p` and
/// `hscroll > large-hscroll-threshold`.
#[test]
fn long_line_hscroll_jump_fires_under_bounded_auto_composition_capture() {
    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    ctx.eval_str(
        "(progn
           (set-buffer (get-buffer-create \"*hscroll-jump-autocmp*\"))
           (erase-buffer)
           (insert (make-string 200000 ?a))
           (setq auto-composition-mode t)
           (setq auto-composition-function 'auto-compose-chars)
           (setq truncate-lines t)
           (setq composition-function-table (make-char-table 'composition-function-table))
           (aset composition-function-table ?x (list (vector \".\" 0 'identity))))",
    )
    .expect("setup buffer");
    let buf_id = ctx
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let buf = ctx.edit.buffers.get_mut(buf_id).expect("buffer");
    assert!(buf.refresh_long_line_optimizations(50_000));
    let buf = ctx.edit.buffers.get(buf_id).expect("buffer");
    let snapshot = crate::neovm_bridge::LayoutBufferSnapshot::from_buffer_for_window(
        buf,
        ctx.variables(),
        Some((0, 4_096)),
        crate::display_property::DisplayPropertyTarget::Terminal,
    );
    assert!(
        snapshot
            .layout_automatic_composition_capture_end()
            .is_some(),
        "bounded capture on a 200k buffer with auto-composition-mode must set capture_end"
    );
    let text_len = snapshot.layout_total_emacs_byte_len().get();
    let mut text = Vec::with_capacity(text_len);
    snapshot.layout_copy_emacs_byte_range_to(
        EmacsByteRange::new(EmacsBytePos::ZERO, EmacsBytePos::new(text_len)),
        &mut text,
    );
    let mut skip = HorizontalScrollSkipState::new(
        LineWrapMode::Truncate,
        199_920,
        HorizontalScrollTruncationTarget::FirstVisibleSourceGlyph,
    );
    let position = DisplaySourceTextPosition::new(0, 0);
    let outcome = long_line_hscroll_jump(&text, position, &mut skip, &snapshot, 0, None);
    assert_eq!(
        outcome,
        LongLineHscrollJump::Jumped(DisplaySourceTextPosition::new(199_920, 199_920)),
        "long_line_hscroll_jump must still jump when automatic_composition_capture_end is set"
    );
}

/// Regression: when the hscroll target lies past the current bounded viewport
/// slice, `long_line_hscroll_jump` must return `NeedsMoreText` so the walk
/// grows its read budget in O(1) instead of falling back to per-character
/// `consume_hscroll_skip`. When the target is strictly inside the slice before
/// any newline, it jumps directly without needing the full line.
#[test]
fn long_line_hscroll_jump_handles_bounded_slice_without_walking() {
    let buffer = long_ascii_buffer(200_000);
    let mut short_slice = Vec::with_capacity(65_536);
    buffer.layout_copy_emacs_byte_range_to(
        EmacsByteRange::new(EmacsBytePos::ZERO, EmacsBytePos::new(65_536)),
        &mut short_slice,
    );

    // Target beyond slice: must request more text immediately.
    let mut far_skip = HorizontalScrollSkipState::new(
        LineWrapMode::Truncate,
        199_920,
        HorizontalScrollTruncationTarget::FirstVisibleSourceGlyph,
    );
    assert_eq!(
        long_line_hscroll_jump(
            &short_slice,
            DisplaySourceTextPosition::new(0, 0),
            &mut far_skip,
            &buffer,
            0,
            None,
        ),
        LongLineHscrollJump::NeedsMoreText(DisplaySourceTextPosition::new(65_536, 65_536)),
    );

    // Target strictly inside slice with no preceding newline: jumps immediately.
    let mut near_skip = HorizontalScrollSkipState::new(
        LineWrapMode::Truncate,
        20_000,
        HorizontalScrollTruncationTarget::FirstVisibleSourceGlyph,
    );
    assert_eq!(
        long_line_hscroll_jump(
            &short_slice,
            DisplaySourceTextPosition::new(0, 0),
            &mut near_skip,
            &buffer,
            0,
            None,
        ),
        LongLineHscrollJump::Jumped(DisplaySourceTextPosition::new(20_000, 20_000)),
    );
}
