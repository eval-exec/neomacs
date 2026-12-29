//! GNU Emacs 31.1 parity for runtime divergences, round 27.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `dynamic-library-suffixes` includes the empty suffix
/// (`src/lread.c:5640`).  `treesit_load_language_push_for_each_suffix`
/// (`src/treesit.c:711-742`) therefore tries the unsuffixed
/// `libtree-sitter-LANG` name, and the DETAIL list records that probe
/// first among the user-directory candidates.  The language name is
/// deliberately absent so an installed `json` grammar cannot turn the
/// load into success.
#[test]
fn oracle_treesit_json_detail_first_probe_is_unsuffixed() {
    let form = r#"(file-name-nondirectory
  (car (split-string
        (nth 2 (treesit-language-available-p 'hunt-missing-json t))
        ":")))"#;
    let expect = expect_test::expect![[r#""OK \"libtree-sitter-hunt-missing-json\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `treesit-parser-create` reports the same first failed probe
/// through `treesit-load-language-error` (`src/treesit.c:825-846`).
#[test]
fn oracle_treesit_parser_create_json_first_probe_is_unsuffixed() {
    let form = r#"(file-name-nondirectory
  (car (split-string
        (condition-case err
            (treesit-parser-create 'hunt-missing-json)
          (treesit-load-language-error (nth 2 err)))
        ":")))"#;
    let expect = expect_test::expect![[r#""OK \"libtree-sitter-hunt-missing-json\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU builds the python grammar base name as `libtree-sitter-python`
/// (`src/treesit.c:776-777`) and probes the empty suffix first.
#[test]
fn oracle_treesit_python_detail_first_probe_is_unsuffixed() {
    let form = r#"(file-name-nondirectory
  (car (split-string
        (nth 2 (treesit-language-available-p 'hunt-missing-python t))
        ":")))"#;
    let expect = expect_test::expect![[r#""OK \"libtree-sitter-hunt-missing-python\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU probes the css grammar with the same unsuffixed base name.
#[test]
fn oracle_treesit_css_detail_first_probe_is_unsuffixed() {
    let form = r#"(file-name-nondirectory
  (car (split-string
        (nth 2 (treesit-language-available-p 'hunt-missing-css t))
        ":")))"#;
    let expect = expect_test::expect![[r#""OK \"libtree-sitter-hunt-missing-css\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// After the unsuffixed name, GNU tries ABI-versioned names
/// (`src/treesit.c:731-739`).  On this Tree-sitter build the next json
/// probe is `libtree-sitter-json.15.0`.
#[test]
fn oracle_treesit_json_detail_second_probe_is_abi_15() {
    let form = r#"(file-name-nondirectory
  (car (split-string
        (nth 3 (treesit-language-available-p 'hunt-missing-json t))
        ":")))"#;
    let expect = expect_test::expect![[r#""OK \"libtree-sitter-hunt-missing-json.15.0\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU tries the `.so` suffix only after the empty-suffix probes
/// (`src/treesit.c:711-742`).  Element 8 of the json DETAIL list is
/// therefore `libtree-sitter-json.so`.
#[test]
fn oracle_treesit_json_detail_so_probe_follows_unsuffixed() {
    let form = r#"(file-name-nondirectory
  (car (split-string
        (nth 8 (treesit-language-available-p 'hunt-missing-json t))
        ":")))"#;
    let expect = expect_test::expect![[r#""OK \"libtree-sitter-hunt-missing-json.so\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU also searches the system loader with the unsuffixed name
/// (`src/treesit.c:792-794`).  Element 14 of the json DETAIL list is
/// that bare `libtree-sitter-json` probe.
#[test]
fn oracle_treesit_json_detail_system_probe_is_unsuffixed() {
    let form = r#"(file-name-nondirectory
  (car (split-string
        (nth 14 (treesit-language-available-p 'hunt-missing-json t))
        ":")))"#;
    let expect = expect_test::expect![[r#""OK \"libtree-sitter-hunt-missing-json\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU's last json probe is the `.so.0.0` system-loader name
/// (`src/treesit.c:721-725`).
#[test]
fn oracle_treesit_json_detail_last_probe_is_so_0_0() {
    let form = r#"(file-name-nondirectory
  (car (split-string
        (car (last (treesit-language-available-p 'hunt-missing-json t)))
        ":")))"#;
    let expect = expect_test::expect![[r#""OK \"libtree-sitter-hunt-missing-json.so.0.0\"""#]];
    assert_oracle_parity_expect(form, expect);
}
