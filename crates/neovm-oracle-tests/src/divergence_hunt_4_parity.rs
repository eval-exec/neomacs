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

/// GNU `src/keyboard.c:14607-14608` binds `[sleep-event]` in
/// `special-event-map` to `ignore`.
#[test]
fn oracle_special_event_map_binds_sleep_event() {
    let form = r#"(lookup-key special-event-map [sleep-event])"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4150`) stores `modeline` from
/// `FRAME_WANTS_MODELINE_P`.  `Fframe_parameter` (`src/frame.c:4237`)
/// reads that alist entry.
#[test]
fn oracle_batch_frame_parameter_modeline_is_t() {
    let form = r#"(frame-parameter nil 'modeline)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:292-299` loads `tool-bar` when `x-create-frame`
/// is fbound.  `lisp/tool-bar.el:364-365` then defines
/// `tool-bar-position` as `top` under `move-toolbar`.
#[test]
fn oracle_tool_bar_position_defaults_to_top() {
    let form = r#"(and (boundp 'tool-bar-position) tool-bar-position)"#;
    let expect = expect_test::expect![[r#""OK top""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1213` defines `x-initialized`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_initialized_is_bound_at_startup() {
    let form = r#"(boundp 'x-initialized)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:156` defines `x-dnd-copy-types` as
/// `'("chromium/x-renderer-taint")`.  `lisp/loadup.el:304-309` loads
/// `x-dnd` on an X build.
#[test]
fn oracle_x_dnd_copy_types_defaults_to_chromium_taint() {
    let form = r#"(and (boundp 'x-dnd-copy-types) x-dnd-copy-types)"#;
    let expect = expect_test::expect![[r#""OK (\"chromium/x-renderer-taint\")""#]];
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

/// GNU `lisp/term/x-win.el:1192` defines `x-menu-bar-open`.
/// `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
#[test]
fn oracle_x_menu_bar_open_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-menu-bar-open)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_xmenu` (`src/xmenu.c:2917-2918`) aliases
/// `accelerate-menu` to `x-menu-bar-open-internal` on a GTK or X
/// toolkit build.
#[test]
fn oracle_accelerate_menu_is_fbound_at_startup() {
    let form = r#"(fboundp 'accelerate-menu)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
