//! Deterministic regressions for `delete-other-windows-internal` and
//! `delete-window-internal` selection and `window-use-time` semantics.
//!
//! GNU `Fdelete_other_windows_internal` (`src/window.c:3526-3573`) calls
//! `Fselect_window (target, Qnil)` on the selected frame whenever the kept
//! window (or the surviving leaf chosen by `Fprevious_window` inside a kept
//! internal window) is not already `FRAME_SELECTED_WINDOW (f)`.  Skipping that
//! selection leaves the kept window's `window-use-time` at 0, so a subsequent
//! `display-buffer` fallback via `get-lru-window` picks the wrong window.
//!
//! Expectations are populated from GNU Emacs 31.1 only.

use super::{Resize, Side, WindowOp, program};
use crate::common::assert_oracle_parity_expect;

/// window-oracle-nightly 4-op divergence (`47474992492`):
/// `Split(Left, Nil)` -> `DeleteOtherWindows(1)` -> `Split(Left, Side)` ->
/// `SideWindow(Left, 0)`.
///
/// Step 2 keeps the newly created left window (initially `use-time = 0`) and
/// deletes the previously selected window. GNU selects the kept window via
/// `Fselect_window(window, Qnil)` (`use-time` becomes 2). Step 3 splits it
/// with `window-combination-resize = 'side`, creating a left window with
/// `window-side = 'left` and `window-slot = nil` (`use-time = 0`). On step 4,
/// `display-buffer-in-side-window` returns nil and `display-buffer` falls back
/// to `get-lru-window`, which must choose the left window (`use-time = 0`)
/// rather than the selected right window (`use-time = 2`).
#[test]
fn oracle_delete_other_windows_updates_use_time_for_side_window_fallback() {
    let form = program(&[
        WindowOp::Split {
            window: 0,
            side: Side::Left,
            limit: false,
            resize: Resize::Nil,
        },
        WindowOp::DeleteOtherWindows { window: 1 },
        WindowOp::Split {
            window: 0,
            side: Side::Left,
            limit: false,
            resize: Resize::Side,
        },
        WindowOp::SideWindow {
            side: Side::Left,
            slot: 0,
        },
    ]);
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((ok (h (\"*scratch*\" 0 0 40 24) (\"*scratch*\" 40 0 80 24)) ((1.0 1.0) ((1.0 0.5)) ((1.0 0.5)))) (ok (\"*scratch*\" 0 1 80 25) ((1.0 1.0))) (ok (h (\"*scratch*\" 0 1 40 25) (\"*scratch*\" 40 1 80 25)) ((1.0 1.0) ((1.0 0.5)) ((1.0 0.5)))) (ok (h (\"*side-3*\" 0 1 40 25) (\"*scratch*\" 40 1 80 25)) ((1.0 1.0) ((1.0 0.5)) ((1.0 0.5)))))""#
        ]],
    );
}

/// Direct contract check for GNU `Fdelete_other_windows_internal`
/// (`src/window.c:3497-3573`):
/// - Non-selected leaf: selects it, bumps `window-use-time`, switches
///   `current-buffer`, records buffer, runs `buffer-list-update-hook`.
/// - Already-selected leaf: does not bump `window-use-time` or run the hook.
/// - Internal window whose subtree excludes `selected-window`: selects its
///   last leaf (GNU `Fprevious_window` order), bumps its `use-time`, runs hook.
/// - Internal window whose subtree already contains `selected-window`: keeps
///   selection unchanged without bumping `use-time` or running hook.
/// - `root = nil` on sole window is a no-op; explicit `root == window` errors;
///   minibuffer window errors.
#[test]
fn oracle_delete_other_windows_internal_selection_and_use_time_semantics() {
    let form = r#"
(let ((hook-count 0)
      (text-quoting-style 'grave)
      results)
  (let ((hook-fn (lambda () (setq hook-count (1+ hook-count)))))
    (add-hook 'buffer-list-update-hook hook-fn)
    (unwind-protect
        (progn
          ;; 1. Non-selected leaf on selected frame.
          (let* ((b1 (get-buffer-create "*dow-b1*"))
                 (b2 (get-buffer-create "*dow-b2*"))
                 (w1 (selected-window))
                 (w2 (split-window w1 nil 'left)))
            (set-window-buffer w1 b1)
            (set-window-buffer w2 b2)
            (let ((u1 (window-use-time w1))
                  (u2 (window-use-time w2))
                  (hc0 hook-count))
              (delete-other-windows w2)
              (push (list 'nonselected
                          (eq (selected-window) w2)
                          (buffer-name (current-buffer))
                          u1 u2 (window-use-time w2)
                          (- hook-count hc0)
                          (buffer-name (car (buffer-list))))
                    results)))

          ;; 2. Already-selected leaf on selected frame.
          (let* ((w1 (selected-window))
                 (_w2 (split-window w1 nil 'left))
                 (u1 (window-use-time w1))
                 (hc0 hook-count))
            (delete-other-windows w1)
            (push (list 'selected
                        (eq (selected-window) w1)
                        u1 (window-use-time w1)
                        (- hook-count hc0))
                  results))

          ;; 3. Internal window whose subtree does not contain selected-window.
          (let* ((w1 (selected-window))
                 (w2 (split-window w1 nil 'left))
                 (w3 (split-window w2 nil 'below))
                 (int-win (window-parent w2))
                 (u2 (window-use-time w2))
                 (u3 (window-use-time w3))
                 (hc0 hook-count))
            (delete-other-windows-internal int-win)
            (push (list 'internal-outside
                        (eq (selected-window) w2)
                        (eq (selected-window) w3)
                        u2 (window-use-time w2)
                        u3 (window-use-time w3)
                        (- hook-count hc0))
                  results))

          ;; 4. Internal window whose subtree already contains selected-window.
          (delete-other-windows)
          (let* ((w1 (selected-window))
                 (w2 (split-window w1 nil 'left))
                 (_w3 (split-window w2 nil 'below))
                 (int-win (window-parent w2)))
            (select-window w2)
            (let ((u2 (window-use-time w2))
                  (hc0 hook-count))
              (delete-other-windows-internal int-win)
              (push (list 'internal-inside
                          (eq (selected-window) w2)
                          u2 (window-use-time w2)
                          (- hook-count hc0))
                    results)))

          ;; 5. Root/minibuffer validation.
          (delete-other-windows)
          (let ((w (selected-window)))
            (push (list 'validation
                        (delete-other-windows-internal w nil)
                        (condition-case e
                            (progn (delete-other-windows-internal w w) 'ok)
                          (error (car e)))
                        (condition-case e
                            (progn (delete-other-windows-internal (minibuffer-window)) 'ok)
                          (error (car e))))
                  results)))
      (remove-hook 'buffer-list-update-hook hook-fn)))
  (nreverse results))
"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK ((nonselected t \"*dow-b2*\" 1 0 2 1 \"*dow-b2*\") (selected t 2 2 0) (internal-outside nil t 0 0 0 3 1) (internal-inside t 4 4 0) (validation nil error error))""#
        ]],
    );
}

/// Direct contract check for GNU `Fdelete_window_internal`
/// (`src/window.c:5810-5825`): deleting the globally selected window via
/// `delete-window-internal` calls `Fselect_window (first, Qt)`, switching
/// `current-buffer` without recording (`window-use-time` stays unchanged).
#[test]
fn oracle_delete_window_internal_selected_switches_buffer_without_recording() {
    let form = r#"
(let* ((b1 (get-buffer-create "*dwi-b1*"))
       (b2 (get-buffer-create "*dwi-b2*"))
       (w1 (selected-window))
       (w2 (split-window w1 nil 'left)))
  (set-window-buffer w1 b1)
  (set-window-buffer w2 b2)
  (let ((u2 (window-use-time w2)))
    (window--resize-reset (selected-frame) t)
    (window--resize-this-window w2 (window-size w1 t t) t nil t)
    (delete-window-internal w1)
    (list (eq (selected-window) w2)
          (buffer-name (current-buffer))
          u2
          (window-use-time w2))))
"#;
    assert_oracle_parity_expect(form, expect_test::expect![[r#""OK (t \"*dwi-b2*\" 0 0)""#]]);
}

/// GNU `Fdelete_window_internal` (`src/window.c:5745-5747`, `:5830-5845`)
/// signals and leaves the tree alone unless the staged sizes fill the frame.
#[test]
fn oracle_delete_window_internal_refuses_staged_sizes_that_do_not_fit() {
    let form = r#"
(let* ((b (with-current-buffer (get-buffer-create "*dwi-fit*")
            (insert "one\ntwo\nthree\n") (goto-char 1) (current-buffer)))
       (w1 (selected-window))
       (w2 (split-window w1))
       (full (window-pixel-height (window-parent w1)))
       (try (lambda ()
              (list (condition-case e (delete-window-internal w2) (error e))
                    (window-live-p w2) (length (window-list))
                    (window-pixel-height w1)
                    (with-current-buffer b (point))))))
  (set-window-buffer w2 b)
  (set-window-point w2 5)
  (list (funcall try)
        (progn (window--resize-reset (selected-frame)) (funcall try))
        (progn (window--resize-reset (selected-frame))
               (set-window-new-pixel w1 (1- full))
               (funcall try))
        (progn (window--resize-reset (selected-frame))
               (set-window-new-pixel w1 (1- full))
               (set-window-new-pixel (window-parent w1) (1- full))
               (funcall try))
        (progn (window--resize-reset (selected-frame))
               (set-window-new-pixel w1 full)
               (funcall try))))
"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK (((error \"Deletion failed\") t 2 12 1) ((error \"Deletion failed\") t 2 12 1) ((error \"Deletion failed\") t 2 12 1) ((error \"Deletion failed\") t 2 12 1) (nil nil 1 24 5))""#
        ]],
    );
}

/// The same check covers the whole frame, not only the window's own siblings.
#[test]
fn oracle_delete_window_internal_checks_the_whole_frame() {
    let form = r#"
(let* ((w1 (selected-window))
       (w2 (split-window w1 nil 'right))
       (w3 (split-window w2 nil 'below))
       (try (lambda ()
              (list (condition-case e (delete-window-internal w3) (error e))
                    (length (window-list))
                    (window-pixel-height w1) (window-pixel-height w2)))))
  (list (progn (window--resize-reset (selected-frame))
               (window--resize-this-window w2 (window-pixel-height w3) nil nil t)
               (set-window-new-pixel w1 3)
               (funcall try))
        (progn (window--resize-reset (selected-frame))
               (window--resize-this-window w2 (window-pixel-height w3) nil nil t)
               (funcall try))))
"#;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[r#""OK (((error \"Deletion failed\") 3 24 12) (nil 2 24 24))""#]],
    );
}
