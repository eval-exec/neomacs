//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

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

/// GNU `lisp/x-dnd.el:625` adds `x-dnd-after-move-frame` to
/// `move-frame-functions`.  `lisp/loadup.el:304-309` loads `x-dnd` on an
/// X build, including batch `-Q`.
#[test]
fn oracle_move_frame_functions_includes_x_dnd_after_move_frame() {
    let form = r#"move-frame-functions"#;
    let expect = expect_test::expect![[r#""OK (x-dnd-after-move-frame)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1473` defines `icon-map-list` as
/// `'(x-gtk-stock-map)`.  The X build loads that file from
/// `lisp/loadup.el:304-309`.
#[test]
fn oracle_icon_map_list_defaults_to_x_gtk_stock_map() {
    let form = r#"(list (boundp 'icon-map-list)
      (and (boundp 'icon-map-list) icon-map-list))"#;
    let expect = expect_test::expect![[r#""OK (t (x-gtk-stock-map))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/xfns.c:10498` provides `x`, `:10539-10540` provides
/// `x-toolkit` and `gtk` on a GTK build, and `:10553` provides `cairo`.
#[test]
fn oracle_batch_featurep_reports_gtk_cairo_x_and_x_toolkit() {
    let form = r#"(list (featurep 'gtk) (featurep 'cairo) (featurep 'x) (featurep 'x-toolkit))"#;
    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/vc/vc-hooks.el:1015` adds `vc-refresh-state` to
/// `find-file-hook`, and `lisp/epa-hook.el:114` adds
/// `epa-file-find-file-hook` while Auto Encryption mode is on.
#[test]
fn oracle_find_file_hook_defaults() {
    let form = r#"find-file-hook"#;
    let expect = expect_test::expect![[r#""OK (vc-refresh-state epa-file-find-file-hook)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internal-subr-documentation` (`src/doc.c:392-393`) returns the
/// DOC-file offset of a C primitive as a fixnum.  `function-documentation`
/// (`lisp/simple.el:2762-2765`) returns that raw offset.
#[test]
fn oracle_function_documentation_car_is_fixnum_doc_offset() {
    let form = r#"(integerp (function-documentation 'car))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:304-309` loads `x-dnd` and `term/x-win` on an X
/// build.  Those files provide `x-dnd` (`lisp/x-dnd.el:1743`) and
/// `x-win` / `term/x-win` (`lisp/term/x-win.el:1656-1657`).
#[test]
fn oracle_x_win_and_x_dnd_are_provided_at_startup() {
    let form = r#"(list (featurep 'x-win) (featurep 'x-dnd) (featurep 'term/x-win))"#;
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1375` binds `[drag-n-drop]` in
/// `special-event-map` to `x-dnd-handle-drag-n-drop-event`.
#[test]
fn oracle_special_event_map_binds_drag_n_drop() {
    let form = r#"(lookup-key special-event-map [drag-n-drop])"#;
    let expect = expect_test::expect![[r#""OK x-dnd-handle-drag-n-drop-event""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/keyboard.c:14562-14565` binds `[iconify-frame]` and
/// `[make-frame-visible]` in `special-event-map` to `ignore`.
#[test]
fn oracle_special_event_map_binds_iconify_and_make_frame_visible() {
    let form = r#"(list (lookup-key special-event-map [iconify-frame])
      (lookup-key special-event-map [make-frame-visible]))"#;
    let expect = expect_test::expect![[r#""OK (ignore ignore)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `system-configuration-features` is `EMACS_CONFIG_FEATURES`
/// (`src/emacs.c:3526-3533`, `configure.ac:7677-7678`).  The attested
/// linux-gtk3 oracle reports the GTK3/Cairo/X11 feature set.
#[test]
fn oracle_system_configuration_features_lists_gtk3_cairo_and_x11() {
    let form = r#"system-configuration-features"#;
    let expect = expect_test::expect![[
        r#""OK \"CAIRO DBUS FREETYPE GIF GLIB GMP GNUTLS GSETTINGS HARFBUZZ JPEG LCMS2 LIBXML2 MODULES NOTIFY INOTIFY PDUMPER PNG RSVG SECCOMP SQLITE3 THREADS TIFF TOOLKIT_SCROLL_BARS TREE_SITTER WEBP X11 XDBE XIM XINERAMA XINPUT2 XPM XRANDR GTK3 ZLIB\"""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU provides `font-render-setting` (`src/xsettings.c:1407`),
/// `move-toolbar` (`src/frame.c:7891`), and `xinput2` (`src/xfns.c:10520`)
/// on this attested build.
#[test]
fn oracle_batch_featurep_reports_font_render_move_toolbar_and_xinput2() {
    let form =
        r#"(list (featurep 'font-render-setting) (featurep 'move-toolbar) (featurep 'xinput2))"#;
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:39`, `:60`, and `:92` define `x-dnd-test-function`,
/// `x-dnd-types-alist`, and `x-dnd-known-types`.  `lisp/loadup.el:304-309`
/// loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_variables_are_bound_at_startup() {
    let form = r#"(list (boundp 'x-dnd-known-types)
      (boundp 'x-dnd-types-alist)
      (boundp 'x-dnd-test-function))"#;
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/xfns.c:10542-10548` defines `gtk-version-string` and
/// `:10555-10563` defines `cairo-version-string` on a GTK/Cairo build.
#[test]
fn oracle_gtk_and_cairo_version_strings_are_bound() {
    let form = r#"(list (boundp 'gtk-version-string)
      (boundp 'cairo-version-string)
      (and (boundp 'gtk-version-string) (stringp gtk-version-string))
      (and (boundp 'cairo-version-string) (stringp cairo-version-string)))"#;
    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `charset-after` (`src/charset.c:2071-2085`) returns the charset of
/// the character at POS.  Inserting raw byte 173 into a multibyte buffer
/// yields an eight-bit character.
#[test]
fn oracle_charset_after_raw_byte_is_eight_bit() {
    let form = r#"(with-temp-buffer
      (insert (unibyte-string 173))
      (list (charset-after 1) (char-after 1)))"#;
    let expect = expect_test::expect![[r#""OK (eight-bit 4194221)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1570` binds `[preedit-text]` in
/// `special-event-map` to `x-preedit-text`.
#[test]
fn oracle_special_event_map_binds_preedit_text() {
    let form = r#"(lookup-key special-event-map [preedit-text])"#;
    let expect = expect_test::expect![[r#""OK x-preedit-text""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/keyboard.c:14572-14573` binds `[save-session]` in
/// `special-event-map` to `handle-save-session`.
#[test]
fn oracle_special_event_map_binds_save_session() {
    let form = r#"(lookup-key special-event-map [save-session])"#;
    let expect = expect_test::expect![[r#""OK handle-save-session""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1741` sets `x-dnd-wheel-function` to
/// `x-dnd-note-wheel-movement`.  The C variable starts as nil
/// (`src/xterm.c:32880-32887`).
#[test]
fn oracle_x_dnd_wheel_function_is_set_at_startup() {
    let form = r#"(list (boundp 'x-dnd-wheel-function)
      (and (boundp 'x-dnd-wheel-function) (functionp x-dnd-wheel-function)))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1631` sets `x-dnd-movement-function` to
/// `x-dnd-movement`.  The C variable starts as nil
/// (`src/xterm.c:32873-32878`).  `lisp/loadup.el:304-309` loads
/// `term/x-win` on an X build.
#[test]
fn oracle_x_dnd_movement_function_defaults_to_x_dnd_movement() {
    let form = r#"(list (boundp 'x-dnd-movement-function)
      (and (boundp 'x-dnd-movement-function) x-dnd-movement-function))"#;
    let expect = expect_test::expect![[r#""OK (t x-dnd-movement)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1654` sets `x-input-coding-function` to
/// `x-get-input-coding-system`.  The C variable starts as nil
/// (`src/xterm.c:32981-32986`).
#[test]
fn oracle_x_input_coding_function_is_set_at_startup() {
    let form = r#"(list (boundp 'x-input-coding-function)
      (and (boundp 'x-input-coding-function)
           (functionp x-input-coding-function)))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1535` defines `x-preedit-overlay` as nil.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_preedit_overlay_is_bound_at_startup() {
    let form = r#"(list (boundp 'x-preedit-overlay)
      (and (boundp 'x-preedit-overlay) x-preedit-overlay))"#;
    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1506` defines `x-gtk-stock-cache` as a
/// hash table.  `lisp/loadup.el:304-309` loads `term/x-win` on an
/// X build.
#[test]
fn oracle_x_gtk_stock_cache_is_bound_at_startup() {
    let form = r#"(list (boundp 'x-gtk-stock-cache)
      (and (boundp 'x-gtk-stock-cache) (hash-table-p x-gtk-stock-cache)))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1476` defines `x-dnd-handle-direct-save`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_direct_save_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-direct-save)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1632` sets `x-dnd-unsupported-drop-function`
/// to `x-dnd-handle-unsupported-drop`.
#[test]
fn oracle_x_dnd_unsupported_drop_function_is_set_at_startup() {
    let form = r#"(list (boundp 'x-dnd-unsupported-drop-function)
      (and (boundp 'x-dnd-unsupported-drop-function)
           x-dnd-unsupported-drop-function))"#;
    let expect = expect_test::expect![[r#""OK (t x-dnd-handle-unsupported-drop)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1508` defines `x-gtk-map-stock`,
/// `:1631` uses `x-dnd-movement`, and `:1654` uses
/// `x-get-input-coding-system`.  `lisp/loadup.el:304-309` loads
/// `term/x-win` on an X build.
#[test]
fn oracle_x_win_defines_dnd_input_and_stock_helpers() {
    let form = r#"(list (fboundp 'x-dnd-movement)
      (fboundp 'x-get-input-coding-system)
      (fboundp 'x-gtk-map-stock))"#;
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1377` defines `x-gtk-stock-map`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_gtk_stock_map_is_bound_at_startup() {
    let form = r#"(boundp 'x-gtk-stock-map)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `system-configuration-options` is `EMACS_CONFIG_OPTIONS`
/// (`src/emacs.c:3522-3524`, `configure.ac:7217-7218`).  The attested
/// linux-gtk3 oracle records `--with-x-toolkit=gtk3`.
#[test]
fn oracle_system_configuration_options_includes_gtk3_toolkit() {
    let form = r#"(and (string-match-p "--with-x-toolkit=gtk3"
                          system-configuration-options)
      t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `emacs-version` (`lisp/version.el:115-127`) appends the GTK
/// toolkit and Cairo versions when those features are present.
#[test]
fn oracle_emacs_version_reports_gtk_and_cairo() {
    let form = r#"(list (and (string-match-p "GTK\\+" (emacs-version)) t)
      (and (string-match-p "cairo" (emacs-version)) t))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/version.el:79-84` sets `emacs-build-time` from
/// `current-time` when `emacs-build-system` is available.
#[test]
fn oracle_emacs_build_time_is_a_time_value() {
    let form = r#"(consp emacs-build-time)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/version.el:73-77` sets `emacs-build-system` to
/// `(system-name)` on a non-Android build.
#[test]
fn oracle_emacs_build_system_is_a_string() {
    let form = r#"(stringp emacs-build-system)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `preloaded-file-list` records files loaded while dumping
/// (`src/lread.c:5768-5770`).  `lisp/loadup.el:304-309` loads
/// `x-dnd` and `term/x-win` on an X build.
#[test]
fn oracle_preloaded_file_list_includes_x_win_and_x_dnd() {
    let form = r#"(list (and (member "term/x-win" preloaded-file-list) t)
      (and (member "x-dnd" preloaded-file-list) t))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:114` defines `x-dnd-use-offix-drop` as `files`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_use_offix_drop_defaults_to_files() {
    let form = r#"(list (boundp 'x-dnd-use-offix-drop)
      (and (boundp 'x-dnd-use-offix-drop) x-dnd-use-offix-drop))"#;
    let expect = expect_test::expect![[r#""OK (t files)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:130` defines `x-dnd-direct-save-function` as
/// `x-dnd-save-direct`.  `lisp/loadup.el:304-309` loads `x-dnd` on
/// an X build.
#[test]
fn oracle_x_dnd_direct_save_function_defaults_to_x_dnd_save_direct() {
    let form = r#"(list (boundp 'x-dnd-direct-save-function)
      (and (boundp 'x-dnd-direct-save-function)
           x-dnd-direct-save-function))"#;
    let expect = expect_test::expect![[r#""OK (t x-dnd-save-direct)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1176` defines `x-clipboard-yank`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_clipboard_yank_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-clipboard-yank)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `check_x_display_info` (`src/xfns.c:176-185`) signals when the
/// selected frame is not an X frame and no X display is open.
/// `xw-display-color-p` (`src/xfns.c:5613-5616`) uses that check.
#[test]
fn oracle_xw_display_color_p_signals_when_x_is_uninitialized() {
    let form = r#"(condition-case err
      (xw-display-color-p)
    (error (list (car err) (cadr err))))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_create_frame` (`src/xfns.c:4916-4956`) calls
/// `check_x_display_info`, which signals in batch `-Q`.
#[test]
fn oracle_x_create_frame_signals_when_x_is_uninitialized() {
    let form = r#"(condition-case err
      (progn (x-create-frame nil) 'created)
    (error (list (car err) (cadr err))))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `x-create-frame-with-faces` (`lisp/faces.el:2215`) creates an X
/// frame, so batch `-Q` signals the same uninitialized-X error.
#[test]
fn oracle_x_create_frame_with_faces_signals_when_x_is_uninitialized() {
    let form = r#"(condition-case err
      (progn (x-create-frame-with-faces) 'created)
    (error (list (car err) (cadr err))))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4151`) always stores
/// `unsplittable` from `FRAME_NO_SPLIT_P`.
#[test]
fn oracle_batch_frame_parameters_include_unsplittable() {
    let form = r#"(assq 'unsplittable (frame-parameters))"#;
    let expect = expect_test::expect![[r#""OK (unsplittable)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU tty `Fframe_parameters` (`src/frame.c:4156-4166`) does not
/// store `icon-name` for a non-window frame.
#[test]
fn oracle_batch_frame_parameters_omit_icon_name() {
    let form = r#"(assq 'icon-name (frame-parameters))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU tty `Fframe_parameters` (`src/frame.c:4156-4166`) does not
/// store `title` for a non-window frame.
#[test]
fn oracle_batch_frame_parameters_omit_title() {
    let form = r#"(assq 'title (frame-parameters))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `init_tty` (`src/term.c:4399-4402`) signals
/// `"Unknown terminal type"` when `tty-type` is missing.
#[test]
fn oracle_make_terminal_frame_without_tty_type_signals_unknown_terminal_type() {
    let form = r#"(condition-case err
      (make-terminal-frame '((tty . "/dev/null")))
    (error (list (car err) (cadr err))))"#;
    let expect = expect_test::expect![[r#""OK (error \"Unknown terminal type\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xw-color-defined-p` (`src/xfns.c:5581-5587`) decodes a
/// window-system frame and signals on the batch tty frame.
#[test]
fn oracle_xw_color_defined_p_signals_on_batch_tty_frame() {
    let form = r#"(condition-case err
      (xw-color-defined-p "red")
    (error (list (car err) (cadr err))))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU initializes these history variables to nil:
/// `coding-system-history` (`src/coding.c:11766-11767`),
/// `yes-or-no-p-history` (`src/fns.c:6798`, `:6815`), and
/// `custom-variable-history` (`src/minibuf.c:2500-2501`).
#[test]
fn oracle_history_variables_are_bound_at_startup() {
    let form = r#"(list (boundp 'coding-system-history)
      (boundp 'yes-or-no-p-history)
      (boundp 'custom-variable-history))"#;
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/help.el:1964-1968` and `:1981-1985` default
/// `temp-buffer-max-height` and `temp-buffer-max-width` to functions.
#[test]
fn oracle_temp_buffer_max_height_and_width_are_functions() {
    let form = r#"(list (functionp temp-buffer-max-height)
      (functionp temp-buffer-max-width))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU's standard `obarray` is an obarray object, not a Lisp vector.
/// `obarrayp` accepts it (`src/lread.c:5583`), while `vectorp` does not.
#[test]
fn oracle_standard_obarray_is_not_a_vector() {
    let form = r#"(vectorp obarray)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_gnutls` (`src/gnutls.c:3021-3030`) stores the linked
/// GnuTLS version as a positive integer when the build has GnuTLS.
#[test]
fn oracle_libgnutls_version_is_positive_when_gnutls_is_linked() {
    let form = r#"(and (integerp libgnutls-version) (> libgnutls-version 0))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU provides `xwidget-internal` only from `src/xwidget.c:4003`,
/// which is compiled under `HAVE_XWIDGETS`.  The attested linux-gtk3
/// oracle is built without xwidgets.
#[test]
fn oracle_xwidget_internal_is_not_provided_on_linux_gtk3() {
    let form = r#"(featurep 'xwidget-internal)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:212` loads `international/charprop.el`, which
/// registers the titlecase property from `uni-titlecase.el`
/// (`charprop.el:72`).  The attested dump records that file in
/// `preloaded-file-list`.
#[test]
fn oracle_preloaded_file_list_includes_uni_titlecase() {
    let form = r#"(and (member "uni-titlecase.el"
                    (mapcar #'file-name-nondirectory preloaded-file-list))
               t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/files.el:1198-1199` defines
/// `locate-dominating-stop-dir-regexp` with single backslashes before
/// each slash in the UNC alternative.
#[test]
fn oracle_locate_dominating_stop_dir_regexp_default() {
    let form = r#"locate-dominating-stop-dir-regexp"#;
    let expect = expect_test::expect![[
        r#""OK \"\\\\`\\\\(?:[\\\\/][\\\\/][^\\\\/]+[\\\\/]\\\\|/\\\\(?:net\\\\|afs\\\\|\\\\.\\\\.\\\\.\\\\)/\\\\)\\\\'\"""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/files.el:3509` defines
/// `set-auto-mode--find-matching-alist-entry`.
#[test]
fn oracle_set_auto_mode_find_matching_alist_entry_is_fbound() {
    let form = r#"(fboundp 'set-auto-mode--find-matching-alist-entry)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU binds `inhibit-try-cursor-movement` only under `GLYPH_DEBUG`
/// (`src/xdisp.c:39107-39119`).  The attested production oracle leaves
/// it unbound.
#[test]
fn oracle_inhibit_try_cursor_movement_is_unbound_without_glyph_debug() {
    let form = r#"(boundp 'inhibit-try-cursor-movement)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/treesit.el:5798` defines `treesit-auto-install-grammar`,
/// but batch `-Q` does not load `treesit`, so the variable stays unbound.
#[test]
fn oracle_treesit_auto_install_grammar_is_unbound_at_batch_startup() {
    let form = r#"(boundp 'treesit-auto-install-grammar)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `--no-site-lisp` is a C command-line flag (`src/emacs.c:316`,
/// `:2035`), not a Lisp variable.
#[test]
fn oracle_no_site_lisp_is_not_interned() {
    let form = r#"(intern-soft "no-site-lisp")"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `build_details` is a C variable (`src/emacs.c:224`, `:2037-2038`),
/// not a Lisp variable.
#[test]
fn oracle_build_details_is_not_interned() {
    let form = r#"(intern-soft "build-details")"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_character` creates `char-width-table` with a nil subtype
/// (`src/character.c:1112-1115`).
#[test]
fn oracle_char_width_table_subtype_is_nil() {
    let form = r#"(char-table-subtype char-width-table)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/minibuffer.el:3986-3998` builds
/// `minibuffer-local-filename-syntax` from `make-syntax-table`, then
/// turns punctuation into symbols and makes `/`, `:`, and `\` punctuation.
#[test]
fn oracle_minibuffer_filename_syntax_treats_slash_as_punctuation() {
    let form = r#"(with-syntax-table minibuffer-local-filename-syntax
  (mapcar #'char-syntax '(?/ ?: ?\\ ?. ?a ?-)))"#;
    let expect = expect_test::expect![[r#""OK (46 46 46 95 119 95)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_character` creates `printable-chars` with a nil subtype
/// (`src/character.c:1128-1131`).
#[test]
fn oracle_printable_chars_subtype_is_nil() {
    let form = r#"(char-table-subtype printable-chars)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1347` registers the X display-name pattern on
/// `display-format-alist` when `x-win` is loaded.
#[test]
fn oracle_display_format_alist_registers_x_display_pattern() {
    let form = r#"display-format-alist"#;
    let expect =
        expect_test::expect![[r#""OK ((\"\\\\`.*:[0-9]+\\\\(\\\\.[0-9]+\\\\)?\\\\'\" . x))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:294-296` fills `x-keysym-table` with the
/// Latin-1 keysyms, including 160.  `syms_of_xterm` creates the table
/// (`src/xterm.c:32796-32798`).
#[test]
fn oracle_x_keysym_table_maps_latin1_keysym_160() {
    let form = r#"(list (hash-table-count x-keysym-table)
      (gethash 160 x-keysym-table))"#;
    let expect = expect_test::expect![[r#""OK (899 160)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/subr.el:4677-4679` signals
/// `"This Emacs binary lacks sound support"` when
/// `play-sound-internal` is not fbound.  The attested linux-gtk3
/// oracle is built without sound.
#[test]
fn oracle_play_sound_reports_gnu_missing_sound_message() {
    let form = r#"(condition-case err
    (play-sound '(sound :file "/tmp/no-such-sound.wav"))
  (error (list (car err) (cadr err))))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"This Emacs binary lacks sound support\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU registers `play-sound-internal` only under `HAVE_SOUND`
/// (`src/sound.c:1428`, `:1547-1554`).  The attested linux-gtk3
/// oracle is built without sound.
#[test]
fn oracle_play_sound_internal_is_not_fbound_without_sound() {
    let form = r#"(fboundp 'play-sound-internal)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU registers `x-load-color-file` only when the build lacks
/// `HAVE_X_WINDOWS` (`src/xfaces.c:7250-7251`, `:7582-7584`).  The
/// attested linux-gtk3 oracle is an X build.
#[test]
fn oracle_x_load_color_file_is_not_fbound_on_x_build() {
    let form = r#"(fboundp 'x-load-color-file)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not intern `completion--flex-score-last-md`.
#[test]
fn oracle_completion_flex_score_last_md_is_not_interned() {
    let form = r#"(intern-soft "completion--flex-score-last-md")"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1591-1598` defines `x-device-class`, and
/// `"Virtual core pointer"` returns `core-pointer`.
#[test]
fn oracle_x_device_class_virtual_core_pointer_is_core_pointer() {
    let form = r#"(and (fboundp 'x-device-class)
     (eq (x-device-class "Virtual core pointer") 'core-pointer))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/menu-bar.el:1409-1413` binds `[showhide-tool-bar]` to the
/// movable tool-bar submenu when `menu-bar-showhide-tool-bar-menu` is a
/// keymap.  That menu is created under `move-toolbar`
/// (`lisp/menu-bar.el:1179-1180`).
#[test]
fn oracle_menu_bar_showhide_tool_bar_is_a_submenu() {
    let form = r#"(keymapp (lookup-key menu-bar-showhide-menu [showhide-tool-bar]))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
