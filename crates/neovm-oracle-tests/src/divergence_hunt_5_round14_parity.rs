//! GNU Emacs 31.1 parity for valid-input divergences, round 14.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fmake_category_table` (`src/category.c:246-259`) builds a
/// category table with two extra slots (`src/category.c:426`).  Extra
/// slot 1 stays nil, so the printed table contains `category-table nil`.
/// `print_object` (`src/print.c:2615-2617`) prints a char-table as `#^[...]`.
#[test]
fn oracle_make_category_table_prints_nil_extra_slot() {
    let form =
        r#"(and (string-match-p "category-table nil" (prin1-to-string (make-category-table))) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `init_category_once` (`src/category.c:428-432`) builds
/// `standard-category-table` as a category table.  Empty subtables print
/// as `#^^[3 0 nil ...]` (`src/print.c:2619-2628`).
#[test]
fn oracle_standard_category_table_prints_nil_subtable_slots() {
    let form = r#"(let ((s (prin1-to-string (standard-category-table))))
  (and (string-match-p "\\[3 0 nil" s) t))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit__linecol_cache` (`src/treesit.c:5227-5242`) returns
/// `(:line LINE :col COL :bytepos BYTEPOS)`.  A fresh batch buffer
/// starts from `TREESIT_EMPTY_LINECOL` (`src/treesit.c:493`).
/// `test/src/treesit-tests.el:241-242` records the same initial plist.
#[test]
fn oracle_treesit_linecol_cache_starts_empty() {
    let form = r#"(equal (treesit--linecol-cache) '(:line 0 :col 0 :bytepos 0))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit__linecol_cache` (`src/treesit.c:5236-5242`) omits
/// `:pos`.  After `treesit--linecol-cache-set`, the returned plist has
/// no `:pos` key.
#[test]
fn oracle_treesit_linecol_cache_omits_pos() {
    let form = r#"(progn
  (treesit--linecol-cache-set 1 2 3)
  (plist-member (treesit--linecol-cache) :pos))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit__linecol_at` (`src/treesit.c:5187-5203`) returns
/// `(LINE . COL)` from the buffer-local cache.  In a fresh batch
/// buffer whose cache is still `TREESIT_EMPTY_LINECOL`
/// (`src/treesit.c:493`), position 1 reports line 0.
#[test]
fn oracle_treesit_linecol_at_one_reports_cached_line() {
    let form = r#"(treesit--linecol-at 1)"#;
    let expect = expect_test::expect![[r#""OK (0 . 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftty_suppress_bold_inverse_default_colors`
/// (`src/xfaces.c:6825-6838`) stores SUPPRESS and returns SUPPRESS.
#[test]
fn oracle_tty_suppress_bold_inverse_default_colors_returns_t() {
    let form = r#"(tty-suppress-bold-inverse-default-colors t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `apply_modifiers` (`src/keyboard.c:7638-7655`) stores modified
/// event symbols on the base symbol's `modifier-cache`.  The dumped
/// keyboard maps leave that cache populated for `nil`.
#[test]
fn oracle_nil_modifier_cache_is_present() {
    let form = r#"(get nil 'modifier-cache)"#;
    let expect = expect_test::expect![[r#""OK ((0))""#]];
    assert_oracle_parity_expect(form, expect);
}
