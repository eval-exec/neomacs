//! Oracle parity for fontification during offscreen measurement
//! (emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9, src/xdisp.c
//! `window_text_pixel_size`).
//!
//! Each row returns the measured size and the distinct positions given to
//! the hook: how often a declining function is retried is not compared.

use crate::common::assert_oracle_parity_expect;

/// The measuring iterator enters `fontification-functions` at each
/// unfontified stop (src/xdisp.c:4660-4790).
#[test]
fn oracle_window_text_pixel_size_fontifies_what_it_measures() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "hello world\nab\ncd" 'mf-mark #'window-text-pixel-size))"##;
    let expect = expect_test::expect![[r##""OK ((11 . 3) (1 4 7 10 13 16))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// Text the hook hides takes no columns.
#[test]
fn oracle_window_text_pixel_size_measures_the_fontified_text() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "hello world\nab\ncd" 'mf-hide #'window-text-pixel-size))"##;
    let expect = expect_test::expect![[r##""OK ((8 . 3) (1))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `start_display` fontifies at FROM, and the walk then rewinds to the line
/// start and stops after loading the element at TO (src/xdisp.c:11811-11936).
#[test]
fn oracle_window_text_pixel_size_fontifies_from_then_the_line_start() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "hello world\nab\ncd" 'mf-mark (lambda () (window-text-pixel-size nil 3 6))))"##;
    let expect = expect_test::expect![[r##""OK ((3 . 1) (3 1 6))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// The same rule for a range that starts inside a line.
#[test]
fn oracle_window_text_pixel_size_range_measures_the_fontified_text() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "hello world\nab\ncd" 'mf-hide (lambda () (window-text-pixel-size nil 3 8))))"##;
    let expect = expect_test::expect![[r##""OK ((3 . 1) (3))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// The walk stops at Y-LIMIT, so later text is never fontified.
#[test]
fn oracle_window_text_pixel_size_fontifies_no_text_past_y_limit() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure (apply #'concat (make-list 50 "line\n")) 'mf-mark-line
              (lambda () (window-text-pixel-size nil nil nil nil 3))))"##;
    let expect = expect_test::expect![[r##""OK ((4 . 3) (1 6 11 16))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `buffer-text-pixel-size` shares the walk (src/xdisp.c `Fbuffer_text_pixel_size`).
#[test]
fn oracle_buffer_text_pixel_size_measures_the_fontified_text() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "hello world\nab\ncd" 'mf-hide #'buffer-text-pixel-size))"##;
    let expect = expect_test::expect![[r##""OK ((8 . 3) (1))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// A function that marks nothing does not stop the measurement.
#[test]
fn oracle_window_text_pixel_size_calls_a_declining_function() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "hello world\nab\ncd" (lambda (pos) (push pos mf-calls)) #'window-text-pixel-size))"##;
    let expect = expect_test::expect![[r##""OK ((11 . 3) (1))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// Stops are characters, not bytes.
#[test]
fn oracle_window_text_pixel_size_measures_multibyte_text_after_the_hook() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "\u00e9\u00e9\u6f22\u5b57 abc\n\u00e9" 'mf-mark #'window-text-pixel-size))"##;
    let expect = expect_test::expect![[r##""OK ((10 . 2) (1 4 7 10))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `dsafe_call1` mutes errors, not throws, and the buffer is restored.
#[test]
fn oracle_window_text_pixel_size_throw_from_the_hook_escapes() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (list (catch 'out (mf-measure "hello world\nab\ncd" (lambda (_) (throw 'out 'thrown)) #'window-text-pixel-size))
        (buffer-name)))"##;
    let expect = expect_test::expect![[r##""OK (thrown \"measured\")""##]];
    assert_oracle_parity_expect(form, expect);
}

/// A walk that meets ZV before TO goes back to the last row origin, so that
/// row adds height and no width (`move_it_to`, src/xdisp.c:11032-11057).
/// With X-LIMIT it does not go back.
#[test]
fn oracle_window_text_pixel_size_drops_the_last_row_width_when_the_hook_shortens_the_text() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (defvar mf-keep nil)
  (defun mf-shorten (_)
    (put-text-property (point-min) (point-max) 'fontified t)
    (when (> (point-max) mf-keep) (delete-region mf-keep (point-max))))
  (mapcar (lambda (args)
            (with-temp-buffer
              (setq mf-keep (car args))
              (car (mf-measure "hello\nab\ncd\nefghijk\nx" 'mf-shorten
                               (lambda ()
                                 (apply #'window-text-pixel-size nil (cdr args)))))))
          '((4) (4 3) (4 nil nil 40) (4 3 nil 40) (7) (8) (8 6) (12) (17) (17 nil nil 40))))"##;
    let expect = expect_test::expect![[
        r##""OK ((0 . 1) (0 . 1) (3 . 1) (1 . 1) (5 . 1) (5 . 2) (0 . 2) (5 . 3) (5 . 4) (5 . 4))""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// TO = t is resolved before `start_display`, then kept as a character
/// position.
#[test]
fn oracle_window_text_pixel_size_finds_to_before_the_hook_runs() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "ab\ncd\n\n\n"
              (lambda (_)
                (put-text-property (point-min) (point-max) 'fontified t)
                (when (= (buffer-size) 8)
                  (save-excursion (goto-char 1) (insert (propertize "wxyz\n" 'fontified t)))))
              (lambda () (window-text-pixel-size nil nil t))))"##;
    let expect = expect_test::expect![[r##""OK ((4 . 2) nil)""##]];
    assert_oracle_parity_expect(form, expect);
}

/// Text inserted before TO moves other characters into the range.
#[test]
fn oracle_window_text_pixel_size_counts_characters_when_the_hook_inserts() {
    let form = r##"(progn
  (defvar mf-calls nil)
  (defun mf-measure (text function measure)
    (switch-to-buffer "measured")
    (insert text)
    (goto-char (point-min))
    (setq-local fontification-functions (list function))
    (setq mf-calls nil)
    (list (funcall measure) (delete-dups (reverse mf-calls))))
  (defun mf-mark (pos)
    (push pos mf-calls)
    (put-text-property pos (min (point-max) (+ pos 3)) 'fontified t))
  (defun mf-mark-line (pos)
    (push pos mf-calls)
    (save-excursion
      (goto-char pos)
      (put-text-property pos (min (point-max) (1+ (line-end-position))) 'fontified t)))
  (defun mf-hide (pos)
    (push pos mf-calls)
    (put-text-property (point-min) (point-max) 'fontified t)
    (put-text-property 2 5 'invisible t))
  (mf-measure "hello world\nab\ncd"
              (lambda (pos)
                (push pos mf-calls)
                (put-text-property (point-min) (point-max) 'fontified t)
                (goto-char 1)
                (insert (propertize "\u6f22\u6f22" 'fontified t)))
              #'window-text-pixel-size))"##;
    let expect = expect_test::expect![[r##""OK ((15 . 2) (1))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fline_pixel_height` (`src/xdisp.c:1545-1578`) runs the display iterator
/// at point and across point's screen line on non-GUI frames too, invoking
/// `fontification-functions` along that line without touching later lines.
#[test]
fn oracle_line_pixel_height_fontifies_selected_line_only() {
    let form = r##"(progn
  (defun lph-probe (text pt)
    (let ((log nil))
      (switch-to-buffer (generate-new-buffer "lph"))
      (insert text)
      (goto-char pt)
      (setq-local fontification-functions
                  (list (lambda (pos)
                          (push pos log)
                          (put-text-property pos (min (point-max) (+ pos 4)) 'fontified t))))
      (list (line-pixel-height) (delete-dups (reverse log)))))
  (list
   (lph-probe "hello world\nab\ncd" 7)
   (lph-probe "hello world\nab\ncd" 1)
   (lph-probe "first\nhello world\nthird" 10)))"##;
    let expect = expect_test::expect![[r##""OK ((1 (7 1 5 11)) (1 (1 5 9)) (1 (10 7 14 18)))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// On wrapped lines, `line-pixel-height` stops at the end of point's screen
/// line and never fontifies later wrapped screen lines.
#[test]
fn oracle_line_pixel_height_fontifies_wrapped_screen_line_and_stops() {
    let form = r##"(progn
  (defun lph-wrap (pt)
    (let ((log nil))
      (switch-to-buffer (generate-new-buffer "lph-wrap"))
      (insert (make-string 100 ?x))
      (goto-char pt)
      (setq-local fontification-functions
                  (list (lambda (pos)
                          (push pos log)
                          (put-text-property pos (min (point-max) (+ pos 4)) 'fontified t))))
      (list (line-pixel-height) (delete-dups (reverse log)))))
  (list (lph-wrap 1) (lph-wrap 90)))"##;
    let expect = expect_test::expect![[
        r##""OK ((1 (1 5 9 13 17 21 25 29 33 37 41 45 49 53 57 61 65 69 73 77)) (1 (90 1 5 9 13 17 21 25 29 33 37 41 45 49 53 57 61 65 69 73 77 81 85 89 94 98)))""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// `line-pixel-height` walks the selected window's buffer even when another
/// buffer is current, restores `current-buffer`, and evaluates `display` `when`
/// specs along the line.
#[test]
fn oracle_line_pixel_height_uses_selected_window_buffer_and_evaluates_display_when() {
    let form = r##"(progn
  (defvar lph-when-seen nil)
  (setq lph-when-seen nil)
  (let ((log nil))
    (switch-to-buffer (generate-new-buffer "lph-win"))
    (insert "hello world\nab\ncd")
    (put-text-property 1 3 'display (list 'when '(progn (setq lph-when-seen t) t) "XX"))
    (goto-char 7)
    (setq-local fontification-functions
                (list (lambda (pos)
                        (push pos log)
                        (put-text-property pos (min (point-max) (+ pos 4)) 'fontified t))))
    (let ((h (with-temp-buffer (line-pixel-height))))
      (list h lph-when-seen (delete-dups (reverse log))))))"##;
    let expect = expect_test::expect![[r##""OK (1 t (7 1 5 11))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// Edge positions for `line-pixel-height`: point on newline closes the current
/// line, point at `point-max` rewinds to the final line start, and an empty
/// buffer invokes no fontification.
#[test]
fn oracle_line_pixel_height_handles_newline_eob_and_empty_buffer() {
    let form = r##"(progn
  (defun lph-edge (text pt)
    (let ((log nil))
      (switch-to-buffer (generate-new-buffer "lph-edge"))
      (insert text)
      (goto-char pt)
      (setq-local fontification-functions
                  (list (lambda (pos)
                          (push pos log)
                          (put-text-property pos (min (point-max) (+ pos 4)) 'fontified t))))
      (list (line-pixel-height) (delete-dups (reverse log)))))
  (list
   (lph-edge "abc\ndef\nghi" 4)
   (lph-edge "hello world\nab\ncd" 18)
   (lph-edge "" 1)))"##;
    let expect = expect_test::expect![[r##""OK ((1 (4 1)) (1 (16)) (1 nil))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `line-pixel-height` rewinds past invisible newlines (`back_to_previous_visible_line_start`,
/// `src/xdisp.c:7808-7835`) so earlier segments of point's screen line run
/// `fontification-functions` and `display` `(when ...)` specs.
#[test]
fn oracle_line_pixel_height_rewinds_past_invisible_newlines() {
    let form = r##"(progn
  (defvar lph-invis-when nil)
  (setq lph-invis-when nil)
  (let ((log nil))
    (switch-to-buffer (generate-new-buffer "lph-invis-nl"))
    (insert "ab\ncd\nef\n")
    (put-text-property 3 4 'invisible t)
    (put-text-property 6 7 'invisible t)
    (put-text-property 1 2 'display '(when (progn (setq lph-invis-when t) t) "A"))
    (goto-char 8)
    (setq-local fontification-functions
                (list (lambda (pos)
                        (push pos log)
                        (put-text-property pos (min (point-max) (+ pos 2)) 'fontified t))))
    (list (line-pixel-height) lph-invis-when (delete-dups (reverse log)))))"##;
    let expect = expect_test::expect![[r##""OK (1 t (8 1 3 5 7))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// With `truncate-lines` enabled, `line-pixel-height` scans at most
/// `MAX_NEWLINE_DISTANCE` (500) hidden elements past the right edge before
/// shortcutting to the newline when no `display` property or overlay lies
/// ahead (`forward_to_next_line_start`, `src/xdisp.c:7668-7749`), and keeps
/// scanning when a `display` property lies in the tail.
#[test]
fn oracle_line_pixel_height_bounds_truncated_line_tail_at_max_newline_distance() {
    let form = r##"(progn
  (defun lph-trunc (with-tail-display)
    (let ((calls 0) (max-pos 0))
      (switch-to-buffer (generate-new-buffer "lph-trunc"))
      (setq-local truncate-lines t)
      (insert (make-string 800 ?a) "\n")
      (when with-tail-display
        (put-text-property 700 701 'display "X"))
      (goto-char (point-min))
      (setq-local fontification-functions
                  (list (lambda (pos)
                          (setq calls (1+ calls))
                          (setq max-pos (max max-pos pos))
                          (put-text-property pos (min (point-max) (+ pos 1)) 'fontified t))))
      (list (line-pixel-height) calls max-pos)))
  (list (lph-trunc nil) (lph-trunc t)))"##;
    let expect = expect_test::expect![[r##""OK ((1 579 579) (1 801 801))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `line-pixel-height` derives its visible screen-line start AFTER the initial
/// `fontification-functions` call at `PT` (both when the hook hides or reveals
/// a preceding newline, even while another buffer is current), and the
/// truncated-tail shortcut suppresses trailing `point-max` overlays on later
/// lines.
#[test]
fn oracle_line_pixel_height_post_fontify_visibility_and_truncated_eob_overlay() {
    let form = r##"(progn
  (defvar lph-case-flag nil)
  (defun lph-hook-hide ()
    (setq lph-case-flag nil)
    (switch-to-buffer (generate-new-buffer "lph-hook-hide"))
    (setq-local bidi-display-reordering nil)
    (insert "ab\ncd\n")
    (put-text-property 1 2 'display '(when (progn (setq lph-case-flag t) t) "A"))
    (goto-char 5)
    (setq-local fontification-functions
                (list (lambda (pos)
                        (when (= pos 5)
                          (put-text-property 3 4 'invisible t))
                        (put-text-property (point-min) (point-max) 'fontified t))))
    (list (with-temp-buffer (line-pixel-height)) lph-case-flag))
  (defun lph-hook-reveal ()
    (setq lph-case-flag nil)
    (switch-to-buffer (generate-new-buffer "lph-hook-reveal"))
    (setq-local bidi-display-reordering nil)
    (insert "ab\ncd\n")
    (put-text-property 3 4 'invisible t)
    (put-text-property 1 2 'display '(when (progn (setq lph-case-flag t) t) "A"))
    (goto-char 5)
    (setq-local fontification-functions
                (list (lambda (pos)
                        (when (= pos 5)
                          (remove-text-properties 3 4 '(invisible nil)))
                        (put-text-property (point-min) (point-max) 'fontified t))))
    (list (with-temp-buffer (line-pixel-height)) lph-case-flag))
  (defun lph-trunc-eob-ov ()
    (setq lph-case-flag nil)
    (switch-to-buffer (generate-new-buffer "lph-trunc-eob"))
    (setq-local truncate-lines t)
    (insert (make-string 800 ?a) "\nsecond\n")
    (let ((ov (make-overlay (point-max) (point-max))))
      (overlay-put ov 'before-string
                   (propertize "E" 'display '(when (progn (setq lph-case-flag t) t) "E"))))
    (goto-char (point-min))
    (list (line-pixel-height) lph-case-flag))
  (list (lph-hook-hide) (lph-hook-reveal) (lph-trunc-eob-ov)))"##;
    let expect = expect_test::expect![[r##""OK ((1 t) (1 nil) (1 nil))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `line-pixel-height` rewinds past `display`-replaced newlines (text property,
/// overlay spanning the newline, or added by `fontification-functions`), while
/// stopping at a non-replacing `(raise ...)` display property on the newline
/// (`src/xdisp.c:7850-7878`).
#[test]
fn oracle_line_pixel_height_rewinds_past_display_replaced_newlines() {
    let form = r##"(progn
  (defvar dnr-flag nil)
  (defun dnr-lph-text-prop ()
    (setq dnr-flag nil)
    (with-temp-buffer
      (set-window-buffer (selected-window) (current-buffer))
      (setq-local bidi-display-reordering nil)
      (insert "ab\ncd\n")
      (put-text-property 1 2 'display '(when (progn (setq dnr-flag t) t) "A"))
      (put-text-property 3 4 'display "X")
      (goto-char 5)
      (list (line-pixel-height) dnr-flag)))
  (defun dnr-lph-overlay ()
    (setq dnr-flag nil)
    (with-temp-buffer
      (set-window-buffer (selected-window) (current-buffer))
      (setq-local bidi-display-reordering nil)
      (insert "ab\ncd\n")
      (put-text-property 1 2 'display '(when (progn (setq dnr-flag t) t) "A"))
      (let ((ov (make-overlay 2 5)))
        (overlay-put ov 'display "X"))
      (goto-char 5)
      (list (line-pixel-height) dnr-flag)))
  (defun dnr-lph-fontify ()
    (setq dnr-flag nil)
    (with-temp-buffer
      (set-window-buffer (selected-window) (current-buffer))
      (setq-local bidi-display-reordering nil)
      (insert "ab\ncd\n")
      (put-text-property 1 2 'display '(when (progn (setq dnr-flag t) t) "A"))
      (setq-local fontification-functions
                  (list (lambda (pos)
                          (when (= pos 5)
                            (put-text-property 3 4 'display "X"))
                          (put-text-property (point-min) (point-max) 'fontified t))))
      (goto-char 5)
      (list (line-pixel-height) dnr-flag)))
  (defun dnr-lph-raise-stops ()
    (setq dnr-flag nil)
    (with-temp-buffer
      (set-window-buffer (selected-window) (current-buffer))
      (setq-local bidi-display-reordering nil)
      (insert "ab\ncd\n")
      (put-text-property 1 2 'display '(when (progn (setq dnr-flag t) t) "A"))
      (put-text-property 3 4 'display '(raise 0.2))
      (goto-char 5)
      (list (line-pixel-height) dnr-flag)))
  (defun dnr-lph-comp (from to)
    (setq dnr-flag nil)
    (with-temp-buffer
      (set-window-buffer (selected-window) (current-buffer))
      (setq-local bidi-display-reordering nil)
      (insert "ab\ncd\n")
      (put-text-property 1 2 'display '(when (progn (setq dnr-flag t) t) "A"))
      (compose-region from to "X")
      (goto-char 5)
      (list (line-pixel-height) dnr-flag)))
  (list (dnr-lph-text-prop) (dnr-lph-overlay) (dnr-lph-fontify) (dnr-lph-raise-stops)
        (dnr-lph-comp 3 5) (dnr-lph-comp 3 4)))"##;
    let expect = expect_test::expect![[r##""OK ((1 t) (1 t) (1 t) (1 nil) (1 t) (1 nil))""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `window-text-pixel-size` rewinds past `display`-replaced and `invisible`
/// newlines (including those added by `fontification-functions`) so `start_x`
/// and empty-range height match GNU (`src/xdisp.c:7808-7878, 11867-11912`).
#[test]
fn oracle_window_text_pixel_size_rewinds_past_replaced_and_invisible_newlines() {
    let form = r##"(list
  (with-temp-buffer
    (set-window-buffer (selected-window) (current-buffer))
    (insert "ab\ncd\n")
    (put-text-property 3 4 'display "XXXXX")
    (put-text-property 4 5 'display '(space :align-to 10))
    (list (window-text-pixel-size (selected-window) 4 6)
          (window-text-pixel-size (selected-window) 4 4)))
  (with-temp-buffer
    (set-window-buffer (selected-window) (current-buffer))
    (insert "ab\ncd\n")
    (let ((ov (make-overlay 3 4)))
      (overlay-put ov 'display "XXXXX"))
    (put-text-property 4 5 'display '(space :align-to 10))
    (window-text-pixel-size (selected-window) 4 6))
  (with-temp-buffer
    (set-window-buffer (selected-window) (current-buffer))
    (insert "ab\ncd\n")
    (put-text-property 3 4 'invisible t)
    (put-text-property 5 6 'display '(space :align-to 10))
    (list (window-text-pixel-size (selected-window) 4 6)
          (window-text-pixel-size (selected-window) 4 4)))
  (with-temp-buffer
    (set-window-buffer (selected-window) (current-buffer))
    (insert "ab\ncd\n")
    (setq-local fontification-functions
                (list (lambda (_p)
                        (put-text-property (point-min) (point-max) 'fontified t)
                        (put-text-property 3 4 'display "XXXXX"))))
    (put-text-property 4 5 'display '(space :align-to 10))
    (window-text-pixel-size (selected-window) 4 6)))"##;
    let expect =
        expect_test::expect![[r##""OK (((4 . 1) (0 . 1)) (4 . 1) ((8 . 1) (0 . 1)) (4 . 1))""##]];
    assert_oracle_parity_expect(form, expect);
}
