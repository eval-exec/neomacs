//! Unibyte buffer layout stepping and `row_route` regression tests (GH #1097).
//!
//! In a unibyte buffer (`enable-multibyte-characters = nil`), every byte
//! (`0x00..=0xFF`) is one character (`1 byte = 1 char`), and bytes `>= 0x80`
//! map via `BYTE8_TO_CHAR` before display-table lookup (`src/xdisp.c:8475-8486`)
//! or render as 4-column octal escapes (`\NNN`). Valid UTF-8 byte sequences
//! stored literally in a unibyte buffer must never be decoded as UTF-8 by
//! layout stepping helpers or the `row_route` fast path.
use super::*;
use neovm_core::buffer::LispCharPos1;
use neovm_core::window::{FrameId, WindowId};

fn prepare_unibyte_snapshot(
    eval: &mut neovm_core::emacs_core::Context,
    frame: FrameId,
    window: WindowId,
    engine: &mut LayoutEngine,
) -> neovm_core::window::WindowDisplaySnapshot {
    let FrameLayoutAttempt::Prepared(_) = engine.redisplay_frame_attempt(eval, frame) else {
        panic!("unibyte frame should prepare");
    };
    eval.frame_manager()
        .get(frame)
        .unwrap()
        .redisplay_snapshot(window)
        .expect("window snapshot should be published")
        .clone()
}

fn setup_unibyte_eval(
    width_cols: u32,
    height_rows: u32,
    setup_lisp: &str,
) -> (neovm_core::emacs_core::Context, FrameId, WindowId) {
    let width_px = width_cols * 8 + 16;
    let height_px = (height_rows + 2) * 16;
    let (mut eval, frame, _buffer, window) = incr_editing_frame("", width_px, height_px);
    eval.eval_str(setup_lisp)
        .unwrap_or_else(|err| panic!("setup lisp failed: {err:?}"));
    (eval, frame, window)
}

fn window_start_end(eval: &mut neovm_core::emacs_core::Context) -> (i64, i64) {
    let ws = eval
        .eval_str("(window-start)")
        .expect("window-start")
        .as_int()
        .expect("window-start int");
    let we = eval
        .eval_str("(window-end nil t)")
        .expect("window-end")
        .as_int()
        .expect("window-end int");
    (ws, we)
}

#[test]
fn unibyte_truncate_lines_over_valid_utf8_bytes_keeps_rows_in_sync() {
    let (mut eval, frame, window) = setup_unibyte_eval(
        80,
        24,
        r#"(progn
             (set-buffer-multibyte nil)
             (make-local-variable 'truncate-lines)
             (setq truncate-lines t)
             (let ((raw-utf8 (unibyte-string
                              #xe5 #xbd #x93 #xe5 #x89 #x8d #xe7 #x8a #xb6
                              #xe6 #x80 #x81 #xe6 #x99 #x9a #xe4 #xb8 #x8a))
                   (i 0))
               (while (< i 4)
                 (insert (format "[L%02d] ascii line before truncated unibyte utf8 bytes\n" (1+ i)))
                 (setq i (1+ i)))
               (insert "[L05] " (make-string 52 ?a) " " raw-utf8 " tail\n")
               (setq i 0)
               (while (< i 35)
                 (insert (format "[L%02d] following ascii line\n" (+ i 6)))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-start nil (point-min) t))"#,
    );
    let mut engine = LayoutEngine::new_without_font_metrics();
    let snap = prepare_unibyte_snapshot(&mut eval, frame, window, &mut engine);
    assert!(
        snap.rows.len() >= 18,
        "truncated unibyte UTF-8 line must not abort subsequent rows, got only {} rows",
        snap.rows.len()
    );
    let (ws, we) = window_start_end(&mut eval);
    assert_eq!(ws, 1, "window-start must stay at 1");
    assert!(we > 600, "window-end must cover the full window, got {we}");
}

#[test]
fn unibyte_invisible_over_valid_utf8_bytes_keeps_rows_in_sync() {
    let (mut eval, frame, window) = setup_unibyte_eval(
        80,
        24,
        r#"(progn
             (set-buffer-multibyte nil)
             (make-local-variable 'truncate-lines)
             (setq truncate-lines t)
             (let ((raw-utf8 (unibyte-string
                              #xe5 #xbd #x93 #xe5 #x89 #x8d #xe7 #x8a #xb6
                              #xe6 #x80 #x81 #xe6 #x99 #x9a #xe4 #xb8 #x8a))
                   (i 0))
               (insert "[L01] head ")
               (let ((s (point)))
                 (insert raw-utf8)
                 (put-text-property s (point) 'invisible t))
               (insert " tail\n")
               (while (< i 35)
                 (insert (format "[L%02d] after invisible\n" (+ i 2)))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-start nil (point-min) t))"#,
    );
    let mut engine = LayoutEngine::new_without_font_metrics();
    let snap = prepare_unibyte_snapshot(&mut eval, frame, window, &mut engine);
    assert!(
        snap.rows.len() >= 18,
        "invisible unibyte UTF-8 span must not abort layout, got only {} rows",
        snap.rows.len()
    );
    let (ws, we) = window_start_end(&mut eval);
    assert_eq!(ws, 1);
    assert!(we > 400, "window-end must cover the full window, got {we}");
}

#[test]
fn unibyte_row_route_refuses_raw_bytes_and_renders_octal_columns() {
    let (mut eval, frame, window) = setup_unibyte_eval(
        80,
        24,
        r#"(progn
             (setq standard-display-table nil)
             (set-buffer-multibyte nil)
             (make-local-variable 'truncate-lines)
             (setq truncate-lines t)
             (make-local-variable 'buffer-display-table)
             (setq buffer-display-table nil)
             (make-local-variable 'auto-composition-mode)
             (setq auto-composition-mode nil)
             (insert "A" (unibyte-string #xc3 #xa9 #xe4 #xb8 #xad) "Z\n")
             (let ((i 0))
               (while (< i 35)
                 (insert (format "[L%02d] ascii line\n" (+ i 2)))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (forward-line 10)
             (set-window-start nil (point-min) t))"#,
    );
    let mut engine = LayoutEngine::new_without_font_metrics();
    let snap = prepare_unibyte_snapshot(&mut eval, frame, window, &mut engine);
    assert!(
        snap.rows.len() >= 18,
        "row_route must refuse unibyte raw bytes >= 0x80 and render full window, got {} rows",
        snap.rows.len()
    );
    let (ws, _we) = window_start_end(&mut eval);
    assert_eq!(
        ws, 1,
        "row_route must not desync row 1 and force recentering"
    );
    // Line 1 is "A" (1 col) + 5 raw bytes (#xc3 #xa9 #xe4 #xb8 #xad, each 4-col octal)
    // + "Z" at 1-based charpos 7 -> col 21.
    let z_pos = snap
        .point_for_buffer_pos(LispCharPos1::new(7))
        .expect("charpos 7 ('Z') should be recorded on row 0");
    assert_eq!(z_pos.row, 0);
    assert_eq!(
        z_pos.col, 21,
        "'Z' after 'A' and 5 raw unibyte bytes must sit at column 21 (1 + 5*4)"
    );
}

#[test]
fn unibyte_display_table_truncation_uses_byte8_to_char() {
    let (mut eval, frame, window) = setup_unibyte_eval(
        40,
        20,
        r#"(progn
             (set-buffer-multibyte nil)
             (make-local-variable 'truncate-lines)
             (setq truncate-lines t)
             (put 'display-table 'char-table-extra-slots 18)
             (let ((dt (make-char-table 'display-table)))
               ;; GNU BYTE8_TO_CHAR(#xe5) == #x3fffe5
               (aset dt #x3fffe5 (vector ?X ?\n ?Y))
               (make-local-variable 'buffer-display-table)
               (setq buffer-display-table dt))
             (insert (make-string 42 ?a) (unibyte-string #xe5 #xbd #x93) "tail\n")
             (let ((i 0))
               (while (< i 20)
                 (insert (format "[L%02d] after display table\n" (+ i 2)))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-start nil (point-min) t))"#,
    );
    let mut engine = LayoutEngine::new_without_font_metrics();
    let snap = prepare_unibyte_snapshot(&mut eval, frame, window, &mut engine);
    assert!(
        snap.rows.len() >= 15,
        "unibyte truncation with BYTE8 display-table entry must keep layout in sync, got {} rows",
        snap.rows.len()
    );
    let (ws, we) = window_start_end(&mut eval);
    assert_eq!(ws, 1);
    assert!(we > 300, "window-end should cover the window, got {we}");
    // Because BYTE8_TO_CHAR(#xe5) maps to "X\nY", the embedded newline breaks
    // row 0 during truncation and leaves suffix 'Y' on row 1 at charpos 43.
    let row1 = snap
        .rows
        .get(1)
        .expect("row 1 should hold the display-vector suffix after embedded newline");
    assert_eq!(
        row1.start_buffer_pos,
        Some(LispCharPos1::new(43)),
        "row 1 must start at the BYTE8_TO_CHAR(#xe5) charpos (43), not skip past raw newline"
    );
}

#[test]
fn unibyte_hscroll_over_valid_utf8_bytes_keeps_rows_in_sync() {
    // Horizontal scroll over leading valid UTF-8 raw bytes in a unibyte buffer.
    let (mut eval, frame, window) = setup_unibyte_eval(
        80,
        24,
        r#"(progn
             (set-buffer-multibyte nil)
             (make-local-variable 'truncate-lines)
             (setq truncate-lines t)
             (let ((raw-utf8 (unibyte-string #xc3 #xa9 #xe4 #xb8 #xad))
                   (i 0))
               (insert raw-utf8 "VISIBLE_TAIL\n")
               (while (< i 30)
                 (insert (format "[L%02d] hscroll line %s end\n" (+ i 2) raw-utf8))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-start nil (point-min) t)
             (set-window-hscroll nil 8))"#,
    );
    let mut engine = LayoutEngine::new_without_font_metrics();
    let snap = prepare_unibyte_snapshot(&mut eval, frame, window, &mut engine);
    assert!(
        snap.rows.len() >= 18,
        "hscroll over unibyte UTF-8 bytes must not abort rows, got {} rows",
        snap.rows.len()
    );
}

#[test]
fn unibyte_selective_display_over_valid_utf8_bytes_keeps_rows_in_sync() {
    // Selective display hiding indented lines and \r tails containing valid UTF-8 raw bytes.
    let (mut eval, frame, window) = setup_unibyte_eval(
        80,
        24,
        r#"(progn
             (set-buffer-multibyte nil)
             (make-local-variable 'truncate-lines)
             (setq truncate-lines t)
             (make-local-variable 'selective-display)
             (setq selective-display 2)
             (let ((raw-utf8 (unibyte-string #xe5 #xbd #x93 #xe5 #x89 #x8d))
                   (i 0))
               (insert "top " raw-utf8 "\rhidden tail " raw-utf8 "\n")
               (insert "    indented hidden " raw-utf8 "\n")
               (while (< i 25)
                 (insert (format "[L%02d] visible after selective\n" (+ i 3)))
                 (setq i (1+ i))))
             (goto-char (point-min))
             (set-window-start nil (point-min) t))"#,
    );
    let mut engine = LayoutEngine::new_without_font_metrics();
    let snap = prepare_unibyte_snapshot(&mut eval, frame, window, &mut engine);
    assert!(
        snap.rows.len() >= 18,
        "selective-display over unibyte UTF-8 bytes must not abort rows, got {} rows",
        snap.rows.len()
    );
}
