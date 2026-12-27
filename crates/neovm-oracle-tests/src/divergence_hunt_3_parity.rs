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
