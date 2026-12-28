//! Oracle parity for what a window leaves in its buffer when it stops
//! showing it (emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9,
//! src/window.c `unshow_buffer`).
//!
//! Each row returns the buffer's point, then the start and point of the next
//! window that shows the buffer.

use crate::common::assert_oracle_parity_expect;

const HELPERS: &str = r##"(defvar ws-buffer nil)
  (defvar ws-base nil)
  (defun ws-setup ()
    (delete-other-windows)
    (setq ws-base (selected-window))
    (switch-to-buffer (get-buffer-create "base"))
    (setq ws-buffer (get-buffer-create "seen"))
    (with-current-buffer ws-buffer
      (erase-buffer)
      (dotimes (i 90) (insert (format "%d\n" i)))
      (goto-char (point-min))))
  (defun ws-show (start point)
    (let ((window (split-window)))
      (set-window-buffer window ws-buffer)
      (set-window-start window start)
      (set-window-point window point)
      window))
  (defun ws-left ()
    (list (with-current-buffer ws-buffer (point))
          (progn (delete-other-windows)
                 (set-window-buffer nil ws-buffer)
                 (list (window-start) (window-point)))))"##;

fn assert_left(scenario: &str, expect: expect_test::Expect) {
    let form = format!("(progn\n  {HELPERS}\n  {scenario})");
    assert_oracle_parity_expect(&form, expect);
}

/// `Fdelete_window_internal` unshows the window's buffer (src/window.c:5780),
/// so the buffer comes back where the window had it.
#[test]
fn oracle_window_unshow_delete_window() {
    assert_left(
        r##"(ws-setup)
  (delete-window (ws-show 21 41))
  (ws-left)"##,
        expect_test::expect![[r##""OK (41 (21 41))""##]],
    );
}

/// The same for the selected window, as `C-x 0` does.
#[test]
fn oracle_window_unshow_delete_window_selected() {
    assert_left(
        r##"(ws-setup)
  (select-window (ws-show 21 41))
  (delete-window)
  (ws-left)"##,
        expect_test::expect![[r##""OK (41 (21 41))""##]],
    );
}

/// `Fdelete_other_windows_internal` unshows each deleted window
/// (src/window.c:3663).
#[test]
fn oracle_window_unshow_delete_other_windows() {
    assert_left(
        r##"(ws-setup)
  (ws-show 21 41)
  (delete-other-windows ws-base)
  (ws-left)"##,
        expect_test::expect![[r##""OK (41 (21 41))""##]],
    );
}

/// `delete_all_child_windows` visits the next sibling first
/// (src/window.c:8133), so the first window's position stays.
#[test]
fn oracle_window_unshow_first_window_wins() {
    assert_left(
        r##"(ws-setup)
  (let ((second (ws-show 21 41)))
    (ws-show 11 13)
    (delete-other-windows ws-base)
    (list (window-live-p second) (ws-left)))"##,
        expect_test::expect![[r##""OK (nil (13 (11 13)))""##]],
    );
}

/// `Fset_window_configuration` deletes the frame's windows the same way.
#[test]
fn oracle_window_unshow_first_window_wins_in_configuration() {
    assert_left(
        r##"(ws-setup)
  (let ((configuration (current-window-configuration)))
    (ws-show 21 41)
    (ws-show 11 13)
    (set-window-configuration configuration)
    (ws-left))"##,
        expect_test::expect![[r##""OK (13 (11 13))""##]],
    );
}

/// Deleting an internal window unshows its leaves.
#[test]
fn oracle_window_unshow_delete_parent() {
    assert_left(
        r##"(ws-setup)
  (let* ((first (ws-show 21 41)) (window-combination-limit t))
    (with-selected-window first (ws-show 11 13))
    (delete-window (window-parent first))
    (ws-left))"##,
        expect_test::expect![[r##""OK (41 (21 41))""##]],
    );
}

/// Point is clipped to the accessible portion; the start is not.
#[test]
fn oracle_window_unshow_point_is_clipped() {
    assert_left(
        r##"(ws-setup)
  (let ((window (ws-show 21 41)))
    (with-current-buffer ws-buffer (narrow-to-region 5 30))
    (delete-window window)
    (list (with-current-buffer ws-buffer (prog1 (point) (widen))) (ws-left)))"##,
        expect_test::expect![[r##""OK (30 (30 (21 30)))""##]],
    );
}

/// The selected window's buffer already holds point
/// (src/window.c:2526); the start is still taken.
#[test]
fn oracle_window_unshow_selected_window_keeps_point() {
    assert_left(
        r##"(ws-setup)
  (switch-to-buffer ws-buffer)
  (goto-char 7)
  (let ((window (ws-show 21 41)))
    (delete-window window)
    (switch-to-buffer "base")
    (ws-left))"##,
        expect_test::expect![[r##""OK (7 (1 7))""##]],
    );
}

/// A window that was last selected with the buffer, and still shows it,
/// keeps point (src/window.c:2531).
#[test]
fn oracle_window_unshow_last_selected_window_keeps_point() {
    assert_left(
        r##"(ws-setup)
  (let ((last (ws-show 31 51)) (other (ws-show 21 41)))
    (select-window last)
    (goto-char 55)
    (select-window ws-base)
    (with-current-buffer ws-buffer (goto-char 3))
    (delete-window other)
    (list (with-current-buffer ws-buffer (point))
          (progn (delete-window last) (ws-left))))"##,
        expect_test::expect![[r##""OK (3 (55 (31 55)))""##]],
    );
}

/// The selected window goes first here, and then no longer keeps the
/// buffer's point from the window before it.
#[test]
fn oracle_window_unshow_selected_window_goes_first() {
    assert_left(
        r##"(ws-setup)
  (let ((configuration (current-window-configuration))
        (second (ws-show 21 41)))
    (ws-show 11 13)
    (select-window second)
    (goto-char 61)
    (set-window-configuration configuration)
    (ws-left))"##,
        expect_test::expect![[r##""OK (13 (11 13))""##]],
    );
}

/// The same when their parent is deleted.
#[test]
fn oracle_window_unshow_selected_window_goes_first_with_its_parent() {
    assert_left(
        r##"(ws-setup)
  (let* ((first (ws-show 21 41))
         (window-combination-limit t)
         (second (with-selected-window first (split-window))))
    (set-window-start second 11)
    (set-window-point second 13)
    (select-window second)
    (goto-char 61)
    (delete-window (window-parent first))
    (ws-left))"##,
        expect_test::expect![[r##""OK (41 (21 41))""##]],
    );
}
