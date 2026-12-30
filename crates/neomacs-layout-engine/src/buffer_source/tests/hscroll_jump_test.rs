//! GNU's long-line hscroll jump (`src/xdisp.c:25896-25920`).
//!
//! `fast_move_it_horizontally` seats the iterator at the first visible
//! boundary in one step.

use super::super::row_lifecycle::{LongLineHscrollJump, long_line_hscroll_jump};
use crate::display_source::DisplaySourceTextPosition;
use crate::neovm_bridge::LayoutBufferView;
use neovm_core::buffer::{Buffer, BufferId, EmacsBytePos, EmacsByteRange};
use neovm_core::emacs_core::Value;
use std::num::NonZeroU32;

fn columns(columns: usize) -> NonZeroU32 {
    NonZeroU32::new(columns as u32).expect("the window is scrolled")
}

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

/// The jump lands at the edge of the window however long the line is, without
/// a walk over the characters before it.
#[test]
fn long_line_hscroll_jump_lands_at_the_window_edge() {
    for len in [200_000, 400_000] {
        let buffer = long_ascii_buffer(len);
        let mut text = Vec::with_capacity(len);
        buffer.layout_copy_emacs_byte_range_to(
            EmacsByteRange::new(EmacsBytePos::ZERO, EmacsBytePos::new(len)),
            &mut text,
        );
        let jump = |columns| {
            let start = DisplaySourceTextPosition::new(0, 0);
            long_line_hscroll_jump(&text, start, columns, &buffer, 0, None)
        };
        assert_eq!(
            jump(columns(len - 80)),
            LongLineHscrollJump::WindowEdge(DisplaySourceTextPosition::new(
                len - 80,
                len as i64 - 80
            )),
        );
        assert_eq!(
            jump(columns(len)),
            LongLineHscrollJump::LineEnd(DisplaySourceTextPosition::new(len, len as i64)),
        );
    }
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
    let position = DisplaySourceTextPosition::new(0, 0);
    let outcome = long_line_hscroll_jump(&text, position, columns(199_920), &snapshot, 0, None);
    assert_eq!(
        outcome,
        LongLineHscrollJump::WindowEdge(DisplaySourceTextPosition::new(199_920, 199_920)),
        "long_line_hscroll_jump must still jump when automatic_composition_capture_end is set"
    );
}

/// Regression: when the hscroll target lies past the current bounded viewport
/// slice, `long_line_hscroll_jump` must return `NeedsMoreText` so the walk
/// grows its read budget in O(1) instead of laying the line out from its
/// start. When the target is strictly inside the slice before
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
    assert_eq!(
        long_line_hscroll_jump(
            &short_slice,
            DisplaySourceTextPosition::new(0, 0),
            columns(199_920),
            &buffer,
            0,
            None,
        ),
        LongLineHscrollJump::NeedsMoreText(DisplaySourceTextPosition::new(65_536, 65_536)),
    );

    // Target strictly inside slice with no preceding newline: jumps immediately.
    assert_eq!(
        long_line_hscroll_jump(
            &short_slice,
            DisplaySourceTextPosition::new(0, 0),
            columns(20_000),
            &buffer,
            0,
            None,
        ),
        LongLineHscrollJump::WindowEdge(DisplaySourceTextPosition::new(20_000, 20_000)),
    );
}
