//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `lisp/x-dnd.el:520` maps old KDE type 7 to `DndTypeExe`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_dnd_type_exe_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "DndType" "Exe")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1124` maps Motif message 6 to `XmDROP_FINISH`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_xm_drop_finish_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "XmDROP" "_FINISH")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1621` classifies a device whose name
/// contains "button" as `power-button`.  `lisp/loadup.el:304-309`
/// loads `term/x-win` on an X build.
#[test]
fn oracle_power_button_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "power-" "button")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:351` defines `x-dnd-insert-utf16-text`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_insert_utf16_text_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-insert-utf16-text)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1129-1135` defines `x-dnd-motif-to-action`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_motif_to_action_is_bound_at_startup() {
    let form = r#"(boundp 'x-dnd-motif-to-action)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:347-356` loads `term/ns-win` only under
/// `featurep 'ns`.  That file declares `ns-hide-emacs`
/// (`lisp/term/ns-win.el:496`).  The linux-gtk3 oracle does not
/// intern the name.
#[test]
fn oracle_ns_hide_emacs_is_not_interned_on_linux_gtk3() {
    let form = r#"(and (intern-soft (concat "ns-hide-" "emacs")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `drag-mouse-5` at startup.
#[test]
fn oracle_drag_mouse_5_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "drag-mouse-" "5")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `s-right` at startup.
/// `lisp/term/ns-win.el:157` binds `[s-right]` only on an NS build.
#[test]
fn oracle_s_right_is_not_interned_at_batch_startup() {
    let form = r#"(and (intern-soft (concat "s-" "right")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/menu-bar.el:1179-1180` defines
/// `menu-bar-showhide-tool-bar-menu` when `move-toolbar` is provided.
/// `src/frame.c:7885-7891` provides `move-toolbar` on a GTK build.
#[test]
fn oracle_menu_bar_showhide_tool_bar_menu_is_bound() {
    let form = r#"(boundp 'menu-bar-showhide-tool-bar-menu)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 defines `set-auto-mode--find-matching-alist-entry`
/// (`lisp/files.el:3509`).  It does not define
/// `set-auto-mode--from-matching-alist-entry`.
#[test]
fn oracle_set_auto_mode_from_matching_alist_entry_is_not_fbound() {
    let form = r#"(fboundp 'set-auto-mode--from-matching-alist-entry)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:512` maps old KDE type -1 to `DndTypeInvalid`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_dnd_type_invalid_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "DndType" "Invalid")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1622` classifies a device whose name
/// contains "touchpad" as `touchpad`.  `lisp/loadup.el:304-309` loads
/// `term/x-win` on an X build.
#[test]
fn oracle_touchpad_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "touch" "pad")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1609-1610` classifies a device whose name
/// contains "trackpoint" as `trackpoint`.  `lisp/loadup.el:304-309`
/// loads `term/x-win` on an X build.
#[test]
fn oracle_trackpoint_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "track" "point")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:358` defines `x-dnd-insert-ctext`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_insert_ctext_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-insert-ctext)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:347-356` loads `term/ns-win` only under
/// `featurep 'ns`.  That file declares `ns-hide-others`
/// (`lisp/term/ns-win.el:574`).  The linux-gtk3 oracle does not
/// intern the name.
#[test]
fn oracle_ns_hide_others_is_not_interned_on_linux_gtk3() {
    let form = r#"(and (intern-soft (concat "ns-hide-" "others")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `f5` at startup.
#[test]
fn oracle_f5_is_not_interned_at_batch_startup() {
    let form = r#"(and (intern-soft (concat "f" "5")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/callproc.c:2193-2199` sets `emacsclient-program-name` to
/// `"emacsclient"`.
#[test]
fn oracle_emacsclient_program_name_is_emacsclient() {
    let form = r#"emacsclient-program-name"#;
    let expect = expect_test::expect![[r#""OK \"emacsclient\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/minibuffer.el:3986-3998` builds
/// `minibuffer-local-filename-syntax` with `make-syntax-table`.
/// `lisp/subr.el:6547-6553` parents that table to
/// `standard-syntax-table`.
#[test]
fn oracle_minibuffer_filename_syntax_parent_is_standard() {
    let form = r#"(eq (char-table-parent minibuffer-local-filename-syntax)
        (standard-syntax-table))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/dbusbind.c:312-315` refuses a `:session` bus when
/// `DBUS_SESSION_BUS_ADDRESS` is unset.  `XD_SIGNAL2`
/// (`src/dbusbind.c:75-81`) includes the bus in the `dbus-error` data.
#[test]
fn oracle_dbus_init_session_bus_without_address_signals() {
    let form = r#"(condition-case err (dbus--init-bus :session) (dbus-error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"No connection to bus\" :session)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/dbusbind.c:1288-1292` returns the libdbus connection
/// reference count from `dbus--init-bus`.  On this attested linux-gtk3
/// run that count is 2 for `:system`.
#[test]
fn oracle_dbus_init_system_bus_returns_two() {
    let form = r#"(condition-case err (dbus--init-bus :system) (dbus-error err))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/dbusbind.c:1033-1040` signals `dbus-error` with the bus
/// when `dbus-get-unique-name` has no connection.  `XD_SIGNAL2`
/// (`src/dbusbind.c:75-81`) includes that bus in the error data.
#[test]
fn oracle_dbus_get_unique_name_session_error_includes_bus() {
    let form = r#"(condition-case err (dbus-get-unique-name :session) (dbus-error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"No connection to bus\" :session)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not define `neomacs-compositor-scrolling`.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_neomacs_compositor_scrolling_is_not_bound() {
    let form = r#"(let ((s (intern-soft (concat "neomacs-compositor-" "scrolling"))))
  (and s (boundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `backdrop-blur` at startup.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_backdrop_blur_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "backdrop-" "blur")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/minibuffer.el:3986-3998` builds
/// `minibuffer-local-filename-syntax` as its own table.  It is not
/// `eq` to `standard-syntax-table`.
#[test]
fn oracle_minibuffer_filename_syntax_is_not_standard_table() {
    let form = r#"(eq minibuffer-local-filename-syntax (standard-syntax-table))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/sysdep.c:3788` conses the `args` attribute last, so it is
/// the first key of `(process-attributes PID)` on this GNU/Linux build.
#[test]
fn oracle_process_attributes_starts_with_args() {
    let form = r#"(eq (car (mapcar #'car (process-attributes (emacs-pid)))) 'args)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/emacs.c:3557-3559` sets `invocation-name` to the program
/// name used to run Emacs, with directory names omitted.  The oracle
/// harness launches the attested binary through its installed name
/// `emacs-31.1`.
#[test]
fn oracle_invocation_name_is_emacs_31_1() {
    let form = r#"invocation-name"#;
    let expect = expect_test::expect![[r#""OK \"emacs-31.1\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not define
/// `tab-bar--neomacs-navigation-direction`.  The name is built with
/// `concat` so the reader cannot intern it first.
#[test]
fn oracle_tab_bar_navigation_direction_is_not_bound() {
    let form = r#"(let ((s (intern-soft (concat "tab-bar--neomacs-navigation-" "direction"))))
  (and s (boundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern the `:animation` keyword at startup.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_animation_keyword_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat ":ani" "mation")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not define
/// `neomacs--release-startup-gc-ceiling`.  The name is built with
/// `concat` so the reader cannot intern it first.
#[test]
fn oracle_startup_gc_ceiling_release_is_not_fbound() {
    let form = r#"(let ((s (intern-soft (concat "neomacs--release-startup-gc-" "ceiling"))))
  (and s (fboundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/sysdep.c:3620-3637` reads the `comm` field from
/// `/proc/PID/stat`.  The oracle harness launches the attested binary
/// named `emacs-31.1`.
#[test]
fn oracle_process_attributes_comm_is_emacs_31_1() {
    let form = r#"(cdr (assq 'comm (process-attributes (emacs-pid))))"#;
    let expect = expect_test::expect![[r#""OK \"emacs-31.1\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `` `--pcase-macroexpander `` at
/// startup.  The name is built with `concat` so the reader cannot
/// intern it first.
#[test]
fn oracle_backquote_pcase_macroexpander_is_not_interned() {
    let form = r#"(and (intern-soft (concat "`--pcase-" "macroexpander")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `POSITION` at startup.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_position_symbol_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "POSITION" "")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `intro-delay` at startup.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_intro_delay_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "intro-" "delay")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `fingerprinted` at startup.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_fingerprinted_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "finger" "printed")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU batch `-Q` does not intern `pause` at startup.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_pause_is_not_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "pau" "se")) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:457-458` sets `emacs-repository-version` from the
/// source checkout.  The attested dump records the pinned mirror commit.
#[test]
fn oracle_emacs_repository_version_is_mirror_commit() {
    let form = r#"emacs-repository-version"#;
    let expect = expect_test::expect![[r#""OK \"a360712c9d272d950d8d8255ef74570f7e90b7d9\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `DEFVAR_PER_BUFFER ("default-directory", ...)` (`src/buffer.c:5393`)
/// leaves the default value nil.  The current buffer later receives the
/// working directory (`src/buffer.c:4943-4962`).
#[test]
fn oracle_default_directory_default_value_is_nil() {
    let form = r#"(default-value 'default-directory)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/lread.c:5323-5351` builds `load-path` without repeating the
/// same directory basename.
#[test]
fn oracle_load_path_directory_names_are_unique() {
    let form = r#"(let ((names (mapcar (lambda (p)
                         (file-name-nondirectory (directory-file-name p)))
                       load-path)))
  (equal names (delete-dups (copy-sequence names))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el` does not load `term/neo-preload`.  The attested
/// dump does not record that file in `preloaded-file-list`.
#[test]
fn oracle_term_neo_preload_is_not_preloaded() {
    let form = r#"(and (member "term/neo-preload" preloaded-file-list) t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not define `neomacs-cursor-effect`.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_neomacs_cursor_effect_is_not_bound() {
    let form = r#"(let ((s (intern-soft (concat "neomacs-cursor-" "effect"))))
  (and s (boundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/subr.el:3436` searches `load-path` for a library.
/// GNU Emacs 31.1 does not ship `term/neo-win`.
#[test]
fn oracle_term_neo_win_is_not_locatable() {
    let form = r#"(and (locate-library "term/neo-win") t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/subr.el:3436` searches `load-path` for a library.
/// GNU Emacs 31.1 does not ship `term/neo-ns-preload`.
#[test]
fn oracle_term_neo_ns_preload_is_not_locatable() {
    let form = r#"(and (locate-library "term/neo-ns-preload") t)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not define `neomacs-cursor-follow-glyph`.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_neomacs_cursor_follow_glyph_is_not_bound() {
    let form = r#"(let ((s (intern-soft (concat "neomacs-cursor-follow-" "glyph"))))
  (and s (boundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not define `neomacs-main-thread-modules`.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_neomacs_main_thread_modules_is_not_bound() {
    let form = r#"(let ((s (intern-soft (concat "neomacs-main-thread-" "modules"))))
  (and s (boundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not define `neomacs--x-file-dialog-surface`.
/// The name is built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_neomacs_x_file_dialog_surface_is_not_bound() {
    let form = r#"(let ((s (intern-soft (concat "neomacs--x-file-dialog-" "surface"))))
  (and s (boundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not define
/// `neomacs--darwin-super-bindings-installed`.  The name is built with
/// `concat` so the reader cannot intern it first.
#[test]
fn oracle_darwin_super_bindings_installed_is_not_bound() {
    let form = r#"(let ((s (intern-soft (concat "neomacs--darwin-super-bindings-" "installed"))))
  (and s (boundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
