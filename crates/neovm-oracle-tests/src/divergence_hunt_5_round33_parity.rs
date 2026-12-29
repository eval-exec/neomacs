//! GNU Emacs 31.1 parity for runtime divergences, round 33.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `lisp/loadup.el:304-309` loads `x-dnd` on an X build.
/// `lisp/x-dnd.el:519` and `:556` map OffiX/old-KDE type 6 to
/// `DndTypeLink`.  The name is built with `concat` so the reader
/// cannot intern it first.
#[test]
fn oracle_dnd_type_link_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "DndType" "Link")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:521` and `:558` map OffiX/old-KDE type 8 to
/// `DndTypeUrl`.  The attested linux-gtk3 oracle preloads `x-dnd`.
#[test]
fn oracle_dnd_type_url_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "DndType" "Url")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1121` maps Motif message 3 to
/// `XmDROP_SITE_ENTER`.  The attested linux-gtk3 oracle preloads
/// `x-dnd`.
#[test]
fn oracle_xm_drop_site_enter_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "XmDROP_SITE" "_ENTER")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1118` maps Motif message 0 to
/// `XmTOP_LEVEL_ENTER`.  The attested linux-gtk3 oracle preloads
/// `x-dnd`.
#[test]
fn oracle_xm_top_level_enter_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "XmTOP_LEVEL" "_ENTER")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/x-dnd.el:1465-1466` defines `x-dnd-xds-performed`.
/// `lisp/loadup.el:304-309` loads `x-dnd` on an X build, so the
/// variable is bound after batch `-Q`.
#[test]
fn oracle_x_dnd_xds_performed_is_bound_at_startup() {
    let form = r#"(boundp 'x-dnd-xds-performed)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/xterm.c:32796-32798` creates `x-keysym-table` as an
/// `eql` hash table of size 900.  `lisp/term/x-win.el` fills that
/// table while `lisp/loadup.el:304-309` loads the X window-system
/// files.  On this attested dump the table holds 899 entries.
#[test]
fn oracle_x_keysym_table_count_is_899() {
    let form = r#"(hash-table-count x-keysym-table)"#;
    let expect = expect_test::expect![[r#""OK 899""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:294-296` maps Latin-1 keysyms 160 through
/// 255 onto themselves in `x-keysym-table`.  Keysym 255 therefore
/// resolves to 255.
#[test]
fn oracle_x_keysym_table_maps_latin1_keysym_255() {
    let form = r#"(gethash 255 x-keysym-table)"#;
    let expect = expect_test::expect![[r#""OK 255""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:304-309` loads `term/x-win` on an X build.
/// `lisp/term/x-win.el:1657` provides `term/x-win`.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_term_x_win_is_interned_at_startup() {
    let form = r#"(and (intern-soft (concat "term/" "x-win")) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
