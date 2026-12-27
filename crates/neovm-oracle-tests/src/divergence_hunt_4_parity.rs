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
