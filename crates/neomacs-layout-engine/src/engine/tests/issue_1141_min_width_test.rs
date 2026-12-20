//! Regression tests for GNU `(min-width (WIDTH))` display specs (issue #1141).
//!
//! Reference: GNU Emacs 31.1 `src/xdisp.c:display_min_width` (:5773-5875),
//! `handle_display_prop` (:5952-5969), `handle_single_display_spec` (:6264-6278),
//! `set_iterator_to_next` (:9193-9217), and `produce_stretch_glyph` (:32958-32992).

use super::*;
use neovm_core::buffer::LispCharPos1;
use neovm_core::window::{FrameId, WindowId};

fn gui_min_width_frame(cols: u32, rows: u32, char_width: f32) -> (Context, FrameId, WindowId) {
    let (mut eval, frame_id, _buf, window_id) = incr_editing_frame("", cols, rows);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = char_width;
        frame.char_height = 16.0;
        frame.font_pixel_size = 12.0;
        frame.set_window_system(Some(Value::symbol("x")));
        frame.width = (cols as f32 * char_width).round() as u32;
        frame.height = (rows as f32 * 16.0).round() as u32;
        frame.set_window_layout_text_size(cols as i64, rows as i64);
    }
    (eval, frame_id, window_id)
}

fn tty_min_width_frame(cols: u32, rows: u32) -> (Context, FrameId, WindowId) {
    let (mut eval, frame_id, _buf, window_id) = incr_editing_frame("", cols, rows);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
        frame.width = cols;
        frame.height = rows;
        frame.set_window_layout_text_size(cols as i64, rows as i64);
    }
    (eval, frame_id, window_id)
}

fn layout_and_snapshot(
    eval: &mut Context,
    frame_id: FrameId,
    window_id: WindowId,
) -> neovm_core::window::WindowDisplaySnapshot {
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(eval, frame_id);
    eval.frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.redisplay_snapshot(window_id))
        .cloned()
        .expect("window display snapshot after layout")
}

fn point_x_row(snapshot: &neovm_core::window::WindowDisplaySnapshot, pos1: i64) -> (i64, i64) {
    let point = snapshot
        .point_for_buffer_pos(LispCharPos1::new(pos1))
        .unwrap_or_else(|| panic!("missing display point for buffer pos {pos1}"));
    (point.x, point.row)
}

#[test]
fn issue_1141_gui_column_and_pixel_min_width_pad_following_glyphs() {
    let (mut eval, frame_id, window_id) = gui_min_width_frame(80, 20, 7.0);
    eval.eval_str(
        r#"(progn
            (erase-buffer)
            (insert (propertize "A" 'display '(min-width (40))) "B\nAB\n")
            (insert (propertize "X" 'display '(min-width ((16)))) "Y\n")
            (goto-char (point-min)))"#,
    )
    .expect("setup buffer");

    let snap = layout_and_snapshot(&mut eval, frame_id, window_id);
    // Line 0: "A"(min-width (40)) "B\n" -> B at 40 * 7 = 280 px
    assert_eq!(point_x_row(&snap, 2), (280, 0));
    // Line 1: "AB\n" -> plain B at 7 px
    assert_eq!(point_x_row(&snap, 5), (7, 1));
    // Line 2: "X"(min-width ((16))) "Y\n" -> Y at 16 px (ghostel pixel form)
    assert_eq!(point_x_row(&snap, 8), (16, 2));
}

#[test]
fn issue_1141_eq_run_grouping_distinct_runs_and_no_shrink() {
    let (mut eval, frame_id, window_id) = gui_min_width_frame(80, 20, 8.0);
    eval.eval_str(
        r#"(progn
            (erase-buffer)
            (let ((shared (list 'min-width (list 10))))
              (insert (propertize "AB" 'display shared) "C\n"))
            (insert (propertize "A" 'display (list 'min-width (list 10)))
                    (propertize "B" 'display (list 'min-width (list 10)))
                    "C\n")
            (insert (propertize "123456789012" 'display '(min-width (5))) "Z\n")
            (insert (propertize "A" 'display '((min-width (10)) (raise 0.2))) "B\n")
            (goto-char (point-min)))"#,
    )
    .expect("setup buffer");

    let snap = layout_and_snapshot(&mut eval, frame_id, window_id);
    // Line 0: shared eq min-width over "AB" -> B at 8px, C at 10*8=80px
    assert_eq!(point_x_row(&snap, 2), (8, 0));
    assert_eq!(point_x_row(&snap, 3), (80, 0));
    // Line 1: two distinct min-width runs -> B at 80px, C at 160px
    assert_eq!(point_x_row(&snap, 6), (80, 1));
    assert_eq!(point_x_row(&snap, 7), (160, 1));
    // Line 2: text wider than min-width (12 > 5) -> no shrink, Z at 12*8=96px
    assert_eq!(point_x_row(&snap, 21), (96, 2));
    // Line 3: list-form ((min-width (10)) (raise 0.2)) -> B at 80px
    assert_eq!(point_x_row(&snap, 24), (80, 3));
}

#[test]
fn issue_1141_overlays_display_strings_prefixes_and_eob() {
    let (mut eval, frame_id, window_id) = gui_min_width_frame(80, 20, 8.0);
    eval.eval_str(
        r#"(progn
            (erase-buffer)
            ;; Line 0: overlay display min-width on "Y" before "Z"
            (insert "YZ\n")
            (let ((ov (make-overlay 1 2)))
              (overlay-put ov 'display '(min-width (12))))
            ;; Line 1: overlay before-string with min-width
            (let ((p (point)))
              (insert "X\n")
              (let ((ov (make-overlay p p)))
                (overlay-put ov 'before-string
                             (propertize "P" 'display '(min-width (8))))))
            ;; Line 2: buffer min-width followed immediately by overlay after-string
            (let ((p (point)))
              (insert (propertize "A" 'display '(min-width (10))) "B\n")
              (let ((ov (make-overlay p (1+ p))))
                (overlay-put ov 'after-string "Q")))
            ;; Line 3: display replacement string containing internal min-width
            (insert (propertize "R" 'display (propertize "D" 'display '(min-width (9)))) "E\n")
            ;; Line 4: line-prefix with min-width
            (insert (propertize "L\n" 'line-prefix (propertize "P" 'display '(min-width (6)))))
            ;; Line 5: bare EOB with min-width (must NOT pad at bare EOB)
            (insert (propertize "E" 'display '(min-width (20))))
            (goto-char (point-min)))"#,
    )
    .expect("setup buffer");

    let snap = layout_and_snapshot(&mut eval, frame_id, window_id);
    // Line 0: overlay 'display '(min-width (12)) -> Z (pos 2) at 12*8 = 96px
    assert_eq!(point_x_row(&snap, 2), (96, 0));
    // Line 1: overlay before-string "P"(min-width (8)) -> X (pos 4) at 8*8 = 64px
    assert_eq!(point_x_row(&snap, 4), (64, 1));
    // Line 2: "A"(min-width (10)) + after-string "Q" + "B" -> stretch flushes before Q,
    // so Q is at 80px and B (pos 7) is at 88px (matching attested GNU 31.1 oracle).
    assert_eq!(point_x_row(&snap, 7), (88, 2));
    // Line 3: display replacement string "D"(min-width (9)) -> E (pos 10) at 9*8 = 72px
    assert_eq!(point_x_row(&snap, 10), (72, 3));
    // Line 4: line-prefix "P"(min-width (6)) -> L (pos 12) at 6*8 = 48px
    assert_eq!(point_x_row(&snap, 12), (48, 4));
    // Line 5: bare EOB "E"(min-width (20)) -> row end_x stays 8px (1 char), not 160px
    assert_eq!(snap.rows[5].end_x, 8);
}

#[test]
fn issue_1141_tty_column_pixel_truncate_and_wrap_behavior() {
    // 1. TTY columns & pixel form + trailing newline flush
    {
        let (mut eval, frame_id, window_id) = tty_min_width_frame(40, 10);
        eval.eval_str(
            r#"(progn
                (erase-buffer)
                (insert (propertize "A" 'display '(min-width (10))) "B\n")
                (insert (propertize "A" 'display '(min-width ((20)))) "B\n")
                (insert (propertize "AB" 'display '(min-width (10))) "\n")
                (goto-char (point-min)))"#,
        )
        .expect("setup tty buffer");
        let snap = layout_and_snapshot(&mut eval, frame_id, window_id);
        assert_eq!(point_x_row(&snap, 2), (10, 0));
        assert_eq!(point_x_row(&snap, 5), (20, 1));
        assert_eq!(point_x_row(&snap, 9), (10, 2));
        assert_eq!(snap.rows[2].end_x, 10);
    }

    // 2. Truncate lines exceeding window width must suppress the stretch (GNU xdisp.c:5830)
    {
        let (mut eval, frame_id, window_id) = tty_min_width_frame(20, 10);
        eval.eval_str(
            r#"(progn
                (set (make-local-variable 'truncate-lines) t)
                (erase-buffer)
                (insert (propertize "A" 'display '(min-width (10))) "B\n")
                (insert (propertize "A" 'display '(min-width (30))) "B\n")
                (goto-char (point-min)))"#,
        )
        .expect("setup truncate buffer");
        let snap = layout_and_snapshot(&mut eval, frame_id, window_id);
        assert_eq!(point_x_row(&snap, 2), (10, 0));
        assert_eq!(point_x_row(&snap, 5), (1, 1));
    }

    // 3. Wrapped lines exceeding window width clamp the stretch to row edge (19 cols on 20-col TTY,
    // leaving 1 col for the `\` continuation glyph) and wrap B (GNU xdisp.c:32959)
    {
        let (mut eval, frame_id, window_id) = tty_min_width_frame(20, 10);
        eval.eval_str(
            r#"(progn
                (set (make-local-variable 'truncate-lines) nil)
                (erase-buffer)
                (insert (propertize "A" 'display '(min-width (25))) "B\n")
                (goto-char (point-min)))"#,
        )
        .expect("setup wrap buffer");
        let snap = layout_and_snapshot(&mut eval, frame_id, window_id);
        assert_eq!(snap.rows[0].end_x, 19);
        assert_eq!(point_x_row(&snap, 2), (0, 1));
    }
}
