/// Batch 492: display-buffer fallback, window state deep, frame state deep.
use crate::common::assert_oracle_parity;

#[test]
fn div_cx492_display_buffer_fallback() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((display-buffer-fallback-action
           '((display-buffer--maybe-same-window
              display-buffer--maybe-pop-up-window
              display-buffer--maybe-pop-up-frame
              display-buffer--maybe-use-least-recent-window))))
  (let ((buf (get-buffer-create " *cx492-fb*")))
    (window-live-p (display-buffer buf)))
)"##,
        expect,
    );
}

#[test]
fn div_cx492_window_state_deep() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((state (window-state-get (selected-window) t)))
  (list (listp state) (> (length state) 0)))
"##,
        expect,
    );
}

#[test]
fn div_cx492_frame_state_deep() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((state (window-state-get (selected-window) t)))
  (window-state-put state (selected-window) 'safe))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_parameter_get_all() {
    let expect = expect_test::expect![[r#""OK (val-1 val-2)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (set-window-parameter w 'test-1 'val-1)
  (set-window-parameter w 'test-2 'val-2)
  (list (window-parameter w 'test-1) (window-parameter w 'test-2)))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_dedicated() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (set-window-dedicated-p w t)
  (window-dedicated-p w))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_prefer_h_split() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window))
      (split-window-preferred-function 'split-window-sensibly))
  (window-live-p (condition-case e (split-window-sensibly w) (error (car e)))))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_side() {
    let expect = expect_test::expect![[r#""ERR (void-function window-side)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (window-side w))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_atom() {
    let expect = expect_test::expect![[r#""ERR (void-function window-atom)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (window-atom w))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_nest() {
    let expect = expect_test::expect![[r#""ERR (void-function window-nest)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (window-nest w))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_factor() {
    let expect = expect_test::expect![[r#""ERR (void-function window-factor)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (window-factor w))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_combination() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (window-combination-p w t))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_valid() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (window-valid-p w))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_cycle() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (condition-case e (other-window 1) (error (car e))))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_scroll_functions() {
    let expect = expect_test::expect![[r#""OK (nil 0 t nil 0 t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (set-window-scroll-bars w nil)
  (window-scroll-bars w))
"##,
        expect,
    );
}

#[test]
fn div_cx492_window_display_table() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((w (selected-window)))
  (set-window-display-table w nil)
  (window-display-table w))
"##,
        expect,
    );
}
