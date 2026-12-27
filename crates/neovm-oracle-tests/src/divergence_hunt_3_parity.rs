//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `src/emacs.c:3565-3572` documents `installation-directory` as
/// normally nil in an installed Emacs.  The attested oracle is installed
/// under `./tmp/gnu-emacs-oracle`.
#[test]
fn oracle_installed_emacs_installation_directory_is_nil() {
    let form = r#"installation-directory"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/tool-bar.el:364-365` defines `tool-bar-position` as `top`
/// when `move-toolbar` is provided.  `src/frame.c:7885` records that the
/// frame parameter is supported on GTK.
#[test]
fn oracle_tool_bar_position_defaults_to_top() {
    let form = r#"(list (boundp 'tool-bar-position)
      (and (boundp 'tool-bar-position) tool-bar-position))"#;
    let expect = expect_test::expect![[r#""OK (t top)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/keyboard.c:14607-14608` binds `[sleep-event]` in
/// `special-event-map` to `ignore`.
#[test]
fn oracle_special_event_map_binds_sleep_event() {
    let form = r#"(lookup-key special-event-map [sleep-event])"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:212` loads `international/charprop.el`, which
/// registers `special-titlecase` from `uni-special-titlecase.el`
/// (`charprop.el:97`) and `special-uppercase` from
/// `uni-special-uppercase.el` (`charprop.el:77`).  The attested dump
/// records those files in `preloaded-file-list`.
#[test]
fn oracle_preloaded_file_list_includes_uni_special_case_files() {
    let form = r#"(list
  (and (member "uni-special-titlecase.el"
               (mapcar #'file-name-nondirectory preloaded-file-list))
       t)
  (and (member "uni-special-uppercase.el"
               (mapcar #'file-name-nondirectory preloaded-file-list))
       t))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/international/mule-cmds.el:1301-1321` builds
/// `leim-list-header` with `format-message`.  On the attested batch
/// `-Q` oracle, `text-quoting-style` is nil and the header keeps the
/// ASCII quoting of the source string.
#[test]
fn oracle_leim_list_header_keeps_ascii_quotes() {
    let form = r#"(substring leim-list-header
             (string-match "See the function" leim-list-header)
             (+ 40 (string-match "See the function" leim-list-header)))"#;
    let expect = expect_test::expect![[r#""OK \"See the function `register-input-method'\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:120` defines `emacs-session-save`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_emacs_session_save_is_fbound_at_startup() {
    let form = r#"(fboundp 'emacs-session-save)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU loads `lisp/term/ns-win.el` only under `featurep 'ns`
/// (`lisp/loadup.el:347-356`).  The attested linux-gtk3 oracle does not
/// intern `ns-do-hide-emacs`.  The name is built with `concat` so the
/// reader cannot intern it first.
#[test]
fn oracle_ns_do_hide_emacs_is_not_interned_on_linux_gtk3() {
    let form = r#"(and (intern-soft (concat "ns-do-" "hide-emacs")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1192` defines `x-menu-bar-open`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_menu_bar_open_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-menu-bar-open)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:150` defines `emacs-session-restore`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_emacs_session_restore_is_fbound_at_startup() {
    let form = r#"(fboundp 'emacs-session-restore)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:106` defines `x-handle-smid`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_handle_smid_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-handle-smid)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1437` declares `x-dnd-native-test-function`, and
/// `:1451` sets it to `x-dnd-handle-native-drop`.  `lisp/loadup.el:304-309`
/// loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_native_test_function_defaults_to_handle_native_drop() {
    let form = r#"(list (boundp 'x-dnd-native-test-function)
      (and (boundp 'x-dnd-native-test-function)
           x-dnd-native-test-function))"#;
    let expect = expect_test::expect![[r#""OK (t x-dnd-handle-native-drop)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:95` defines `x-handle-parent-id`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_handle_parent_id_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-handle-parent-id)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/xmenu.c:2916-2918` aliases `accelerate-menu` to
/// `x-menu-bar-open-internal` on a GTK or X toolkit build.
#[test]
fn oracle_accelerate_menu_is_fbound_on_gtk_build() {
    let form = r#"(fboundp 'accelerate-menu)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1543` defines `x-clear-preedit-text`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_clear_preedit_text_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-clear-preedit-text)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:212` loads `international/charprop.el`, which
/// registers `special-lowercase` from `uni-special-lowercase.el`
/// (`charprop.el:87`).  The attested dump records that file in
/// `preloaded-file-list`.
#[test]
fn oracle_preloaded_file_list_includes_uni_special_lowercase() {
    let form = r#"(and (member "uni-special-lowercase.el"
                    (mapcar #'file-name-nondirectory preloaded-file-list))
               t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4150`) stores `modeline` from
/// `FRAME_WANTS_MODELINE_P`.  The batch startup frame wants a mode line.
#[test]
fn oracle_batch_frame_parameter_modeline_is_t() {
    let form = r#"(frame-parameter nil 'modeline)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:91` defines `x-handle-no-bitmap-icon`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_handle_no_bitmap_icon_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-handle-no-bitmap-icon)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:112` defines `emacs-session-filename`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_emacs_session_filename_is_fbound_at_startup() {
    let form = r#"(fboundp 'emacs-session-filename)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1206` defines `x-win-suspend-error`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_win_suspend_error_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-win-suspend-error)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1576` defines
/// `x-gtk-use-native-input-watcher`.  `lisp/loadup.el:304-309` loads
/// `term/x-win` on an X build.
#[test]
fn oracle_x_gtk_use_native_input_watcher_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-gtk-use-native-input-watcher)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1509` defines `x-dnd-handle-octet-stream`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_octet_stream_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-octet-stream)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1521` defines `x-dnd-do-direct-save`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_do_direct_save_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-do-direct-save)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1648` defines `x-dnd-handle-xds-drop`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_xds_drop_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-xds-drop)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1616` defines `x-dnd-save-direct-immediately`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_save_direct_immediately_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-save-direct-immediately)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:73` registers the OffiX type name `DndTypeFile`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_dnd_type_file_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "DndType" "File")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1125` maps Motif message 7 to `XmDRAG_DROP_FINISH`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_xm_drag_drop_finish_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "XmDRAG_DROP_" "FINISH")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1536` registers the XDS selection type
/// `application/octet-stream`.  `lisp/loadup.el:304-309` loads `x-dnd`
/// on an X build.
#[test]
fn oracle_application_octet_stream_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "application/" "octet-stream")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:168` defines `x-dnd-debug-errors` as nil.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_debug_errors_defaults_to_nil() {
    let form = r#"(let ((s (intern-soft (concat "x-dnd-debug-" "errors"))))
  (list (and s t) (and s (boundp s)) (and s (boundp s) (symbol-value s))))"#;
    let expect = expect_test::expect![[r#""OK (t t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1500` defines
/// `x-display-cursor-at-start-of-preedit-string` as nil.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_display_cursor_at_start_of_preedit_string_defaults_to_nil() {
    let form = r#"(let ((s (intern-soft (concat "x-display-cursor-at-start-of-" "preedit-string"))))
  (list (and s t) (and s (boundp s)) (and s (boundp s) (symbol-value s))))"#;
    let expect = expect_test::expect![[r#""OK (t t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `down-mouse-4` at startup.  The name
/// is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_down_mouse_4_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "down-mouse-" "4")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU loads `lisp/term/ns-win.el` only under `featurep 'ns`
/// (`lisp/loadup.el:347-356`).  That file declares `ns-input-file`
/// (`lisp/term/ns-win.el:66`).  The linux-gtk3 oracle does not intern
/// the name.
#[test]
fn oracle_ns_input_file_is_not_interned_on_linux_gtk3() {
    let form = r#"(and (intern-soft (concat "ns-input-" "file")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/pixel-scroll.el:677` defines `pixel-scroll-precision`, but
/// batch `-Q` does not load `pixel-scroll`, so the name stays uninterned.
#[test]
fn oracle_pixel_scroll_precision_is_not_interned_at_batch_startup() {
    let form = r#"(and (intern-soft (concat "pixel-scroll-" "precision")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

// --- Round 5 Cases (33–40) ---

/// GNU `lisp/vc/vc-hooks.el:102-104` defaults `vc-ignore-dir-regexp` to
/// `locate-dominating-stop-dir-regexp`.  `lisp/files.el:1198-1199`
/// defines that regexp with single backslashes before each slash in the
/// UNC alternative.
#[test]
fn oracle_vc_ignore_dir_regexp_keeps_single_backslashes() {
    let form = r#"vc-ignore-dir-regexp"#;
    let expect = expect_test::expect![[
        r#""OK \"\\\\`\\\\(?:[\\\\/][\\\\/][^\\\\/]+[\\\\/]\\\\|/\\\\(?:net\\\\|afs\\\\|\\\\.\\\\.\\\\.\\\\)/\\\\)\\\\'\"""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1213` defines `x-initialized` as nil.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build, including
/// batch `-Q`.
#[test]
fn oracle_x_initialized_defaults_to_nil() {
    let form = r#"(list (boundp 'x-initialized)
      (and (boundp 'x-initialized) x-initialized))"#;
    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:74` registers the OffiX type name `DndTypeFiles`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_dnd_type_files_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "DndType" "Files")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1123` maps Motif message 5 to `XmDROP_START`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_xm_drop_start_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "XmDROP_" "START")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:197` maps `XdndActionDirectSave` to `direct-save`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_direct_save_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "direct-" "save")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:622` and `:632` use the frame parameter
/// `dnd-root-window-position`.  `lisp/loadup.el:304-309` loads `x-dnd`
/// on an X build.  The name is built with `concat` so the reader cannot
/// intern it first.
#[test]
fn oracle_dnd_root_window_position_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "dnd-root-window-" "position")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1552` defines `x-preedit-text`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_preedit_text_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-preedit-text)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU loads `lisp/term/ns-win.el` only under `featurep 'ns`
/// (`lisp/loadup.el:347-356`).  That file defines `ns-pop-up-frames`
/// (`lisp/term/ns-win.el:486`).  The linux-gtk3 oracle does not intern
/// the name.  The name is built with `concat` so the reader cannot
/// intern it first.
#[test]
fn oracle_ns_pop_up_frames_is_not_interned_on_linux_gtk3() {
    let form = r#"(and (intern-soft (concat "ns-pop-up-" "frames")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

// --- Round 6 Cases (41–48) ---

/// GNU `lisp/x-dnd.el:518` maps OffiX type 5 to `DndTypeDir`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_dnd_type_dir_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "DndType" "Dir")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1120` maps Motif message 2 to `XmDRAG_MOTION`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_xm_drag_motion_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "XmDRAG_" "MOTION")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `down-mouse-5` at startup.  The name
/// is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_down_mouse_5_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "down-mouse-" "5")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `drag-mouse-4` at startup.  The name
/// is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_drag_mouse_4_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "drag-mouse-" "4")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU loads `lisp/term/ns-win.el` only under `featurep 'ns`
/// (`lisp/loadup.el:347-356`).  That file defines `ns-print-buffer`
/// (`lisp/term/ns-win.el:626`).  The linux-gtk3 oracle does not intern
/// the name.  The name is built with `concat` so the reader cannot
/// intern it first.
#[test]
fn oracle_ns_print_buffer_is_not_interned_on_linux_gtk3() {
    let form = r#"(and (intern-soft (concat "ns-print-" "buffer")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU loads `lisp/term/ns-win.el` only under `featurep 'ns`
/// (`lisp/loadup.el:347-356`).  That file defines `ns-find-file`
/// (`lisp/term/ns-win.el:498`).  The linux-gtk3 oracle does not intern
/// the name.  The name is built with `concat` so the reader cannot
/// intern it first.
#[test]
fn oracle_ns_find_file_is_not_interned_on_linux_gtk3() {
    let form = r#"(and (intern-soft (concat "ns-find-" "file")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:401` defines `x-dnd-choose-type`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_choose_type_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-choose-type)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `s-left` at startup.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_s_left_is_not_interned_at_batch_startup() {
    let form = r#"(and (intern-soft (concat "s-" "left")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

// --- Round 7 Cases (49–56) ---

/// GNU `special-event-map` is populated by `src/keyboard.c:14562-14608`
/// and by X startup files loaded from `lisp/loadup.el:304-309`.  The
/// attested batch `-Q` oracle reports this sorted key set.
#[test]
fn oracle_special_event_map_startup_keys() {
    let form = r#"(let (keys)
  (map-keymap (lambda (k _) (push k keys)) special-event-map)
  (sort keys (lambda (a b)
               (string< (prin1-to-string a) (prin1-to-string b)))))"#;
    let expect = expect_test::expect![[
        r#""OK (config-changed-event dbus-event delete-frame drag-n-drop file-notify focus-in focus-out iconify-frame make-frame-visible move-frame preedit-text save-session sigusr1 sigusr2 sleep-event thread-event)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:60-61` starts `x-dnd-types-alist` with
/// `("text/uri-list" . x-dnd-handle-uri-list)`.  `lisp/loadup.el:304-309`
/// loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_types_alist_starts_with_uri_list() {
    let form = r#"(and (boundp 'x-dnd-types-alist) (car x-dnd-types-alist))"#;
    let expect = expect_test::expect![[r#""OK (\"text/uri-list\" . x-dnd-handle-uri-list)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:92-93` starts `x-dnd-known-types` with
/// `"XdndDirectSave0"`.  `lisp/loadup.el:304-309` loads `x-dnd` on an
/// X build.
#[test]
fn oracle_x_dnd_known_types_starts_with_direct_save() {
    let form = r#"(and (boundp 'x-dnd-known-types) (car x-dnd-known-types))"#;
    let expect = expect_test::expect![[r#""OK \"XdndDirectSave0\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:39` defaults `x-dnd-test-function` to
/// `x-dnd-default-test-function`.  `lisp/loadup.el:304-309` loads
/// `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_test_function_defaults_to_default_test_function() {
    let form = r#"(and (boundp 'x-dnd-test-function) x-dnd-test-function)"#;
    let expect = expect_test::expect![[r#""OK x-dnd-default-test-function""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:365` defines `x-dnd-handle-uri-list`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_uri_list_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-uri-list)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1587` defines `x-dnd-save-direct`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_save_direct_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-save-direct)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:206` defines `x-dnd-init-frame`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_init_frame_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-init-frame)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:235` defines `x-dnd-default-test-function`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_default_test_function_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-default-test-function)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

// --- Round 8 Cases (57–64) ---

/// GNU `lisp/x-dnd.el:200` defines `x-dnd-empty-state` as a 7-element
/// vector of nils.  `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_empty_state_defaults_to_seven_nils() {
    let form = r#"(list (boundp 'x-dnd-empty-state)
      (and (boundp 'x-dnd-empty-state) x-dnd-empty-state))"#;
    let expect = expect_test::expect![[r#""OK (t [nil nil nil nil nil nil nil])""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:174` defines `x-dnd-current-state` as nil.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_current_state_defaults_to_nil() {
    let form = r#"(list (boundp 'x-dnd-current-state)
      (and (boundp 'x-dnd-current-state) x-dnd-current-state))"#;
    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:191-197` maps six XDND action names in
/// `x-dnd-xdnd-to-action`.  `lisp/loadup.el:304-309` loads `x-dnd` on an
/// X build.
#[test]
fn oracle_x_dnd_xdnd_to_action_has_six_entries() {
    let form = r#"(and (boundp 'x-dnd-xdnd-to-action) (length x-dnd-xdnd-to-action))"#;
    let expect = expect_test::expect![[r#""OK 6""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:60-87` defines a 15-entry `x-dnd-types-alist`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_types_alist_has_fifteen_entries() {
    let form = r#"(and (boundp 'x-dnd-types-alist) (length x-dnd-types-alist))"#;
    let expect = expect_test::expect![[r#""OK 15""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:92-107` defines a 15-entry `x-dnd-known-types`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_known_types_has_fifteen_entries() {
    let form = r#"(and (boundp 'x-dnd-known-types) (length x-dnd-known-types))"#;
    let expect = expect_test::expect![[r#""OK 15""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:847` defines `x-dnd-handle-xdnd`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_xdnd_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-xdnd)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1137` defines `x-dnd-handle-motif`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_motif_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-motif)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:585` defines `x-dnd-handle-offix`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_offix_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-offix)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

// --- Round 9 Cases (65–72) ---

/// GNU `lisp/x-dnd.el:156` defaults `x-dnd-copy-types` to
/// `("chromium/x-renderer-taint")`.  `lisp/loadup.el:304-309` loads
/// `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_copy_types_defaults_to_chromium_taint() {
    let form = r#"(list (boundp 'x-dnd-copy-types)
      (and (boundp 'x-dnd-copy-types) x-dnd-copy-types))"#;
    let expect = expect_test::expect![[r#""OK (t (\"chromium/x-renderer-taint\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:774` defines `x-dnd-click-count` as nil.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_click_count_defaults_to_nil() {
    let form = r#"(list (boundp 'x-dnd-click-count)
      (and (boundp 'x-dnd-click-count) x-dnd-click-count))"#;
    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1117-1126` maps nine Motif DND message types.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_motif_message_types_has_nine_entries() {
    let form = r#"(and (boundp 'x-dnd-motif-message-types) (length x-dnd-motif-message-types))"#;
    let expect = expect_test::expect![[r#""OK 9""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:329` defines `x-dnd-handle-moz-url`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_moz_url_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-moz-url)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:346` defines `x-dnd-insert-utf8-text`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_insert_utf8_text_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-insert-utf8-text)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:376` defines `x-dnd-handle-file-name`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_handle_file_name_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-handle-file-name)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:259` defines `x-dnd-forget-drop`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_forget_drop_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-forget-drop)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:278` defines `x-dnd-maybe-call-test-function`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_maybe_call_test_function_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-maybe-call-test-function)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
