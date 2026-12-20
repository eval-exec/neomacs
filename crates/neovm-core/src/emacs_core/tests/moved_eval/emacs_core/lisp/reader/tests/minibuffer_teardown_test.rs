//! Tests for the phased minibuffer teardown boundary
//! (`teardown_expired_minibuffer_phased`).
//!
//! These assert the two teardown invariants neomacs previously dropped: after
//! the boundary runs at the outermost level, the expired ` *Minibuf-N*` has
//! ZERO overlays (the vertico candidate `after-string` overlay is gone) and the
//! minibuffer window is exactly one line tall (the analogue of GNU's
//! unconditional `resize_mini_window (minibuf_window, 0)` at unwind).
//!
//! The test drives the production sequence: erase, then inactive mode with no
//! frame or buffer field borrow live, then restore and resize. The context is
//! the bare constructor (`new_context`). Assertions are unchanged.

use crate::emacs_core::eval::Context;
use crate::emacs_core::minibuffer::{
    acquire_minibuffer_in_state, activate_minibuffer_window_in_state,
    teardown_expired_minibuffer_phased,
};
use crate::window::{DisplayFrameExt, DisplayFrameManagerExt};
use neovm_value::minibuffer_state::MinibufferEntryLevel;
use neovm_value::value::Value;

/// Build a context with a selected frame, an active-looking ` *Minibuf-1*`
/// buffer that carries an overlay, a grown (multi-line) minibuffer window, and a
/// captured `ActiveMinibufferWindowState`, then run the teardown boundary.
///
/// Returns `(minibuf_id, frame_id, mini_window_height_after, mini_char_height)`.
fn run_teardown_and_collect(
    ev: &mut Context,
) -> (
    neovm_edit::buffer::BufferId,
    neovm_value::display_vocab::FrameId,
    f32,
    f32,
) {
    // A normal buffer for the frame's root window.
    let root_buf = ev.edit.buffers.create_buffer("teardown-root");
    let frame_id = ev
        .frame_manager_mut()
        .create_frame("minibuffer-teardown", 200, 320, root_buf);

    // The active minibuffer pool buffer, with prompt text and a candidate
    // overlay (vertico-style after-string overlay) that must NOT survive
    // teardown.
    let minibuf_id =
        acquire_minibuffer_in_state(ev, crate::buffer::MinibufferDepth::new(1)).buffer();
    let _ = ev.edit.buffers.replace_buffer_contents(minibuf_id, "M-x ");
    // `make-overlay` anchors on the *current* buffer when the BUFFER arg is nil;
    // switch to *Minibuf-1* so the candidate overlay lands there.
    let _ = ev.edit.buffers.switch_current(minibuf_id);
    let overlay = neovm_edit::emacs_core::buffer::builtin_make_overlay(
        &mut ev.edit.buffers,
        vec![
            Value::fixnum(1),
            Value::fixnum(1),
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ],
    )
    .expect("make overlay on *Minibuf-1*");
    let _ = overlay; // keep the binding alive

    assert!(
        ev.edit
            .buffers
            .get(minibuf_id)
            .map(|b| !b.overlays().is_empty())
            .unwrap_or(false),
        "precondition: *Minibuf-1* should carry the candidate overlay before teardown"
    );

    // Grow the minibuffer window so it is multi-line, simulating a redisplay
    // that expanded it for the candidate list.
    if let Some(frame) = ev.frame_manager_mut().get_mut(frame_id) {
        frame.grow_mini_window(8);
    }
    let char_h = ev
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .char_height
        .max(1.0);
    let grown_h = ev
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.minibuffer_leaf.as_ref())
        .map(|m| m.bounds().height)
        .expect("mini-window bounds");
    assert!(
        grown_h > char_h + 0.5,
        "precondition: mini-window should be grown multi-line, got {grown_h} (char_h={char_h})"
    );

    // Activate the minibuffer window so we have a saved state to restore.
    let saved = {
        let (frames, mut buffers, minibuffer_selected_window, active_minibuffer_window) =
            ev.frame_manager_buffer_view_and_minibuffer_selection_mut();
        activate_minibuffer_window_in_state(
            frames,
            &mut buffers,
            minibuffer_selected_window,
            active_minibuffer_window,
            minibuf_id,
            MinibufferEntryLevel::Outermost,
        )
        .expect("activate minibuffer window")
    };

    // Outermost teardown: depth_after_pop == 0 (no nested minibuffer remains).
    // Inactive mode is unbound on this bare context, so the phased path's
    // mode step returns nil without running Lisp.
    let outcome = teardown_expired_minibuffer_phased(ev, minibuf_id, 0, saved);
    assert!(
        outcome.inactive_mode_result.is_ok(),
        "teardown inactive-mode hook should succeed"
    );
    outcome.window_restore.apply(ev);

    let height_after = ev
        .frame_manager()
        .get(frame_id)
        .and_then(|f| f.minibuffer_leaf.as_ref())
        .map(|m| m.bounds().height)
        .expect("mini-window bounds after teardown");
    (minibuf_id, frame_id, height_after, char_h)
}

#[test]
fn teardown_deletes_all_overlays_on_expired_minibuffer() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let (minibuf_id, _frame_id, _height_after, _char_h) = run_teardown_and_collect(&mut ev);

    let overlay_count = ev
        .edit
        .buffers
        .get(minibuf_id)
        .map(|b| b.overlays().len())
        .expect("minibuffer buffer present");
    assert_eq!(
        overlay_count, 0,
        "teardown must delete ALL overlays on the expired *Minibuf-1* \
         (the candidate after-string overlay is the carrier of the multi-line \
         content); text-erase alone is not enough"
    );
}

#[test]
fn teardown_force_resizes_mini_window_to_one_line() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let (_minibuf_id, _frame_id, height_after, char_h) = run_teardown_and_collect(&mut ev);

    assert!(
        (height_after - char_h).abs() < 0.5,
        "teardown must force the mini-window back to exactly one line \
         (height {height_after} should equal char height {char_h})"
    );
}

#[test]
fn reused_minibuffer_truncate_lines_reset_invalidates_display_var_fingerprint() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    // Create ` *Minibuf-1*` on a bare context where `minibuffer-mode` is
    // unbound, set `truncate-lines` to `t`, and prime the Tier 2
    // DisplayVarFingerprint memo out-of-pass.
    let minibuf_id =
        acquire_minibuffer_in_state(&mut ev, crate::buffer::MinibufferDepth::new(1)).buffer();
    let _ = ev.edit.buffers.switch_current(minibuf_id);
    ev.eval_str("(set (make-local-variable 'truncate-lines) t)")
        .expect("set truncate-lines on *Minibuf-1*");
    let hits_before_prime = ev.display_var_fingerprint_tier2_hits_for_test();
    let fp_truncated = ev.buffer_display_var_fingerprint(minibuf_id);
    assert_eq!(
        ev.display_var_fingerprint_tier2_hits_for_test(),
        hits_before_prime,
        "first fingerprint call after write must be a Tier 2 miss"
    );
    assert_eq!(ev.buffer_display_var_fingerprint(minibuf_id), fp_truncated);
    assert_eq!(
        ev.display_var_fingerprint_tier2_hits_for_test(),
        hits_before_prime + 1,
        "second fingerprint call must hit Tier 2 memo"
    );

    // Reusing ` *Minibuf-1*` resets `truncate-lines` back to `nil` directly.
    // Without invalidating the Tier 2 memo here, the next call would hit the
    // stale immutable prefix (and panic in debug builds' cross-check).
    let reused_id =
        acquire_minibuffer_in_state(&mut ev, crate::buffer::MinibufferDepth::new(1)).buffer();
    assert_eq!(reused_id, minibuf_id);
    let hits_before_recheck = ev.display_var_fingerprint_tier2_hits_for_test();
    let fp_after_reuse = ev.buffer_display_var_fingerprint(minibuf_id);
    assert_eq!(
        ev.display_var_fingerprint_tier2_hits_for_test(),
        hits_before_recheck,
        "reused minibuffer truncate-lines reset must invalidate Tier 2 (miss)"
    );
    assert_ne!(
        fp_after_reuse, fp_truncated,
        "fingerprint after reused minibuffer resets truncate-lines nil must differ"
    );
}
