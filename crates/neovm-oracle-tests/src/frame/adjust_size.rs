//! Oracle parity: every way to set a frame's text size goes through one resize.
//!
//! GNU `src/frame.c`: `Fset_frame_height`, `Fset_frame_width` and
//! `Fset_frame_size` pass both dimensions to `adjust_frame_size`, which checks
//! both against `frame-windows-min-size` and calls `resize_frame_windows`
//! (`src/window.c:5046`) only for an axis whose inner size changes.

/// Root width and height, minibuffer height and row, text size, native height.
const SHAPE: &str = r#"(shape (lambda ()
  (let ((r (frame-root-window)) (m (minibuffer-window)))
    (list (window-pixel-width r) (window-pixel-height r)
          (window-pixel-height m) (window-top-line m)
          (frame-text-width) (frame-text-height) (frame-pixel-height)))))"#;

fn shape_parity(body: &str, expect: expect_test::Expect) {
    crate::common::assert_oracle_parity_expect(&format!("(let* ({SHAPE}) {body})"), expect);
}

#[test]
fn oracle_setting_one_dimension_leaves_the_other_alone_under_a_tall_minibuffer() {
    shape_parity(
        r#"(let ((mini (minibuffer-window)))
  (set-frame-size nil 90 30)
  (set-window-new-pixel mini 3)
  (set-window-new-pixel (frame-root-window) 27)
  (resize-mini-window-internal mini)
  (list (funcall shape)
        (progn (set-frame-width nil 120) (funcall shape))
        (progn (set-frame-width nil 120) (funcall shape))
        (progn (set-frame-height nil 30) (funcall shape))
        (progn (set-frame-height nil 31) (funcall shape))))"#,
        expect_test::expect![[
            r#""OK ((90 27 3 28 90 30 31) (120 27 3 28 120 30 31) (120 27 3 28 120 30 31) (120 27 3 28 120 30 31) (120 30 1 31 120 31 32))""#
        ]],
    );
}

#[test]
fn oracle_every_frame_resize_asks_for_both_minimum_sizes() {
    crate::common::assert_oracle_parity_expect(
        r#"(let (log)
  (advice-add 'frame-windows-min-size :before
              (lambda (_frame &optional horizontal ignore pixelwise)
                (push (list horizontal ignore pixelwise) log)))
  (list (progn (set-frame-width nil 90) (prog1 (nreverse log) (setq log nil)))
        (progn (set-frame-height nil 30) (prog1 (nreverse log) (setq log nil)))
        (progn (set-frame-size nil 80 25) (nreverse log))))"#,
        expect_test::expect![[
            r#""OK (((t nil t) (nil nil t)) ((t nil t) (nil nil t)) ((t nil t) (nil nil t)))""#
        ]],
    );
}

#[test]
fn oracle_only_an_axis_that_changes_resizes_the_root_window() {
    crate::common::assert_oracle_parity_expect(
        r#"(let (log)
  (set-frame-size nil 80 25)
  (split-window)
  (advice-add 'window--resize-root-window :before
              (lambda (_window &rest args) (push args log)))
  (set-frame-width nil 100)
  (set-frame-width nil 100)
  (set-frame-height nil 40)
  (set-frame-size nil 100 30)
  (set-frame-size nil 80 25)
  (set-frame-size nil 80 25)
  (nreverse log))"#,
        expect_test::expect![[
            r#""OK ((20 t nil t) (15 nil nil t) (-10 nil nil t) (-20 t nil t) (-5 nil nil t))""#
        ]],
    );
}

#[test]
fn oracle_setting_the_height_keeps_a_fixed_size_window() {
    crate::common::assert_oracle_parity_expect(
        r#"(progn
  (set-frame-size nil 80 25)
  (let* ((other (split-window nil 8))
         (heights (lambda () (list (window-pixel-height) (window-pixel-height other)))))
    (set-window-buffer nil (get-buffer-create "fixed-height"))
    (with-current-buffer "fixed-height" (setq-local window-size-fixed 'height))
    (list (funcall heights)
          (progn (set-frame-height nil 45) (funcall heights))
          (progn (set-frame-width nil 60) (funcall heights))
          (progn (set-frame-height nil 25) (funcall heights)))))"#,
        expect_test::expect![[r#""OK ((8 16) (8 36) (8 36) (8 16))""#]],
    );
}

#[test]
fn oracle_minimum_size_parameters_apply_to_the_dimension_not_set() {
    shape_parity(
        r#"(progn
  (set-frame-size nil 80 25)
  (set-frame-parameter nil 'min-width 85)
  (set-frame-parameter nil 'min-height 28)
  (list (progn (set-frame-width nil 90) (funcall shape))
        (progn (set-frame-size nil 80 25) (funcall shape))
        (progn (set-frame-parameter nil 'min-width 95)
               (set-frame-height nil 30)
               (funcall shape))))"#,
        expect_test::expect![[
            r#""OK ((90 27 1 28 90 28 29) (85 27 1 28 85 28 29) (95 29 1 30 95 30 31))""#
        ]],
    );
}

#[test]
fn oracle_later_layouts_keep_the_size_a_batch_frame_was_given() {
    shape_parity(
        r#"(progn
  (set-frame-size nil 100 40)
  (list (progn (set-frame-parameter nil 'width 90) (funcall shape))
        (progn (set-window-configuration (current-window-configuration))
               (funcall shape))))"#,
        expect_test::expect![[r#""OK ((100 39 1 40 100 40 41) (100 39 1 40 100 40 41))""#]],
    );
}
