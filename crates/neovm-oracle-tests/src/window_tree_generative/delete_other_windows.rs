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
use crate::common::{assert_oracle_parity_expect, return_if_neovm_enable_oracle_proptest_not_set};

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
    return_if_neovm_enable_oracle_proptest_not_set!();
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
    return_if_neovm_enable_oracle_proptest_not_set!();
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
    return_if_neovm_enable_oracle_proptest_not_set!();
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
