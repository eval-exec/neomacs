//! GNU Emacs 31.1 parity for runtime divergences, round 34.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fcomposition_get_gstring` (`src/composite.c:1942-1946`) treats a
/// non-font FONT-OBJECT as a terminal.  `decode_live_terminal`
/// (`src/terminal.c:238-243`) signals `wrong-type-argument` with
/// `terminal-live-p` when that argument is a font-spec.
#[test]
fn oracle_composition_get_gstring_font_spec_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 0 1 (font-spec) "a")
  (error err))"#;
    let expect = expect_test::expect![[
        r##""OK (wrong-type-argument terminal-live-p #<font-spec nil nil nil nil nil nil nil nil nil nil nil nil nil>)""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// The same GNU terminal check rejects a window.  Batch `-Q` starts on
/// window 1 of `*scratch*`, so the signaled object is that window.
#[test]
fn oracle_composition_get_gstring_window_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 0 1 (selected-window) "a")
  (error err))"#;
    let expect = expect_test::expect![[
        r##""OK (wrong-type-argument terminal-live-p #<window 1 on *scratch*>)""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// A buffer is likewise not a live terminal.  Batch `-Q` starts in
/// `*scratch*`, so `decode_live_terminal` reports that buffer.
#[test]
fn oracle_composition_get_gstring_buffer_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 0 1 (current-buffer) "a")
  (error err))"#;
    let expect = expect_test::expect![[
        r##""OK (wrong-type-argument terminal-live-p #<buffer *scratch*>)""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `help-map` binds `"b"` to `describe-bindings` (`lisp/help.el:95`).
/// `lisp/help.el:124-126` binds `C-h`, `[help]`, and `[f1]` to
/// `help-command`.  `lisp/menu-bar.el:1985-1987` adds the Describe menu
/// item.  `Fwhere_is_internal` (`src/keymap.c:2625`) collects those keys
/// from shortest to longest.
#[test]
fn oracle_where_is_internal_describe_bindings_lists_help_keys_first() {
    let form = r#"(where-is-internal 'describe-bindings)"#;
    let expect = expect_test::expect![[
        r#""OK ([8 98] [f1 98] [help 98] [menu-bar help-menu describe list-keybindings])""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `help-map` binds `"k"` to `describe-key` (`lisp/help.el:107`).
/// The Describe menu item is `describe-key-1`
/// (`lisp/menu-bar.el:2013-2014`).  `where-is-internal` again returns
/// the keyboard prefixes before that menu path.
#[test]
fn oracle_where_is_internal_describe_key_lists_help_keys_first() {
    let form = r#"(where-is-internal 'describe-key)"#;
    let expect = expect_test::expect![[
        r#""OK ([8 107] [f1 107] [help 107] [menu-bar help-menu describe describe-key-1])""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/menu-bar.el:1409-1413` installs the movable Tool Bar
/// submenu when `menu-bar-showhide-tool-bar-menu` is a keymap.  On this
/// attested linux-gtk3 dump that lookup therefore returns a keymap.
#[test]
fn oracle_showhide_tool_bar_lookup_key_is_keymap() {
    let form = r#"(keymapp (lookup-key (current-global-map)
                    [menu-bar options showhide showhide-tool-bar]))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xd_get_connection_address` (`src/dbusbind.c:1033-1035`) signals
/// `dbus-error` with the bus when no connection is registered.
/// `XD_SIGNAL2` (`src/dbusbind.c:75-81`) includes `:session` in the
/// error data.  `Fdbus_get_unique_name` (`src/dbusbind.c:1307`) uses
/// that helper.
#[test]
fn oracle_dbus_get_unique_name_session_error_includes_bus() {
    let form = r#"(condition-case err
    (dbus-get-unique-name :session)
  (dbus-error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"No connection to bus\" :session)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attributes` (`src/dired.c:1108`) formats the mode string
/// with `filemodestring`.  `ftypelet` (`lib/filemode.c:54-55`) marks a
/// character device with `c`, so `/dev/full` reports `crw-rw-rw-`.
#[test]
fn oracle_file_attribute_modes_dev_full_is_character_device() {
    if !std::path::Path::new("/dev/full").exists() {
        eprintln!("skipping /dev/full mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/full")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}
