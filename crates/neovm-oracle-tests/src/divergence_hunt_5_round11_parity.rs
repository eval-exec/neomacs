//! GNU Emacs 31.1 parity for valid-input divergences, round 11.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Faccessible_keymaps` (`src/keymap.c:2011-2018`) returns every
/// keymap reachable from KEYMAP.  On this attested linux-gtk3 batch
/// dump, `(current-global-map)` reaches 134 such maps.
#[test]
fn oracle_global_map_accessible_keymaps_count_is_134() {
    let form = r#"(= (length (accessible-keymaps (current-global-map))) 134)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `menu-bar.el:1409-1412` installs the movable Tool Bar submenu
/// when `menu-bar-showhide-tool-bar-menu` is a keymap.  That submenu
/// binds `showhide-tool-bar-none` to
/// `menu-bar-showhide-tool-bar-menu-customize-disable`
/// (`lisp/menu-bar.el:1231-1233`).
#[test]
fn oracle_tool_bar_none_menu_item_is_where_is_reachable() {
    let form = r#"(where-is-internal 'menu-bar-showhide-tool-bar-menu-customize-disable (current-global-map))"#;
    let expect = expect_test::expect![[
        r#""OK ([menu-bar options showhide showhide-tool-bar showhide-tool-bar-none])""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// When the movable Tool Bar submenu is installed, GNU does not bind
/// `toggle-tool-bar-mode-from-frame` on the Show/Hide Tool Bar item
/// (`lisp/menu-bar.el:1409-1416`).
#[test]
fn oracle_toggle_tool_bar_mode_from_frame_is_not_on_showhide_menu() {
    let form = r#"(where-is-internal 'toggle-tool-bar-mode-from-frame (current-global-map))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU registers `x-file-dialog` as a C primitive on a GTK build
/// (`src/xfns.c:9665`, `:10632-10633`).  `Fsubrp` (`src/data.c:510-517`)
/// therefore returns t for that function object.
#[test]
fn oracle_x_file_dialog_is_a_subr() {
    let form = r#"(subrp (symbol-function 'x-file-dialog))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:549` defines `x-dnd-offix-id-to-name` when
/// `x-dnd.el` is loaded.  The attested linux-gtk3 oracle preloads that
/// library, so the variable is bound after batch `-Q`.
#[test]
fn oracle_x_dnd_offix_id_to_name_is_bound() {
    let form = r#"(boundp 'x-dnd-offix-id-to-name)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1459-1460` defines `x-dnd-xds-current-file`.
#[test]
fn oracle_x_dnd_xds_current_file_is_bound() {
    let form = r#"(boundp 'x-dnd-xds-current-file)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:312` defines `x-dnd-save-state`.
#[test]
fn oracle_x_dnd_save_state_is_fbound() {
    let form = r#"(fboundp 'x-dnd-save-state)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
