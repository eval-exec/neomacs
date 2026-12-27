//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Frename_file` on EXDEV (`src/fileio.c:2828-2847`) copies a regular
/// file, then removes the source by calling the Lisp `delete-file` cell.
#[test]
fn oracle_rename_file_cross_device_file_calls_delete_file() {
    let form = r#"(let* ((temporary-file-directory "/tmp")
       (src (make-temp-file "rffile" nil nil "x"))
       (dst (format "/dev/shm/rffile-%d" (emacs-pid)))
       calls)
  (if (equal (file-attribute-device-number (file-attributes src))
             (file-attribute-device-number (file-attributes "/dev/shm")))
      'inconclusive-same-filesystem
    (advice-add 'delete-file :before
                (lambda (&rest _) (push 'del calls)))
    (rename-file src dst)
    (prog1 (list (nreverse calls)
                 (file-exists-p dst)
                 (file-exists-p src)
                 (with-temp-buffer (insert-file-contents dst) (buffer-string)))
      (ignore-errors (delete-file dst)))))"#;
    let expect = expect_test::expect![[r#""OK ((del) t nil \"x\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Frename_file` on EXDEV (`src/fileio.c:2830-2847`) recreates a
/// symlink, then removes the source by calling the Lisp `delete-file` cell.
#[test]
fn oracle_rename_file_cross_device_symlink_calls_delete_file() {
    let form = r#"(let* ((temporary-file-directory "/tmp")
       (target (make-temp-file "rftgt" nil nil "x"))
       (src (make-temp-name "/tmp/rfsym"))
       (dst (format "/dev/shm/rfsym-%d" (emacs-pid)))
       calls)
  (make-symbolic-link target src)
  (if (equal (file-attribute-device-number (file-attributes src))
             (file-attribute-device-number (file-attributes "/dev/shm")))
      'inconclusive-same-filesystem
    (advice-add 'delete-file :before
                (lambda (&rest _) (push 'del calls)))
    (rename-file src dst)
    (prog1 (list (nreverse calls)
                 (file-exists-p dst)
                 (file-exists-p src)
                 (and (file-symlink-p dst) t))
      (ignore-errors (delete-file dst))
      (ignore-errors (delete-file src))
      (ignore-errors (delete-file target)))))"#;
    let expect = expect_test::expect![[r#""OK ((del) t nil t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_frame` (`src/frame.c:7495-7501`) initializes
/// `make-pointer-invisible` to `t`.
#[test]
fn oracle_make_pointer_invisible_default_is_t() {
    let form = r#"(list (default-value 'make-pointer-invisible) make-pointer-invisible)"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_keyboard` (`src/keyboard.c:14352-14360`) initializes
/// `selection-inhibit-update-commands` to
/// `(handle-switch-frame handle-select-window)`.
#[test]
fn oracle_selection_inhibit_update_commands_default() {
    let form = r#"selection-inhibit-update-commands"#;
    let expect = expect_test::expect![[r#""OK (handle-switch-frame handle-select-window)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/window.el:9977` defines `fit-frame-to-buffer-margins` as
/// `'(nil nil nil nil)`.
#[test]
fn oracle_fit_frame_to_buffer_margins_default() {
    let form = r#"fit-frame-to-buffer-margins"#;
    let expect = expect_test::expect![[r#""OK (nil nil nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/character.c:1128-1136` leaves control characters unset in
/// `printable-chars`, and `lisp/international/characters.el:1616-1617`
/// documents that the default is nil for control characters.
#[test]
fn oracle_printable_chars_control_characters_are_nil() {
    let form = r#"(list (aref printable-chars 0)
      (aref printable-chars 9)
      (aref printable-chars 10)
      (aref printable-chars 65)
      (aref printable-chars 127)
      (aref printable-chars 160))"#;
    let expect = expect_test::expect![[r#""OK (nil nil nil t nil t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1374` adds `x-dnd-init-frame` to
/// `after-make-frame-functions` on an X build, including batch `-Q`.
#[test]
fn oracle_after_make_frame_functions_includes_x_dnd_init_frame() {
    let form = r#"after-make-frame-functions"#;
    let expect = expect_test::expect![[r#""OK (x-dnd-init-frame)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `DEFVAR_PER_BUFFER ("mode-name", ...)` (`src/buffer.c:5222-5227`)
/// initializes the default to nil.  A new buffer later receives
/// `"Fundamental"` (`src/buffer.c:1146`).
#[test]
fn oracle_mode_name_default_value_is_nil() {
    let form = r#"(default-value 'mode-name)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
