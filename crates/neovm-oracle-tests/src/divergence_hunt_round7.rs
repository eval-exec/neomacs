//! GNU Emacs 31.1 parity for Round 7 runtime behavioral divergences.
//!
//! Round 7 records buffer, completion, treesit, process, and auto-mode
//! forms that still diverge from the attested linux-gtk3 oracle at mirror
//! commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The checked-in
//! expectations are GNU's printed results from that oracle.  These tests
//! currently fail on NEO Emacs `main` because the observed results still
//! diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `get-buffer-create` rejects an empty name
/// (`src/buffer.c:592-593`).
#[test]
fn oracle_get_buffer_create_rejects_empty_name() {
    let form = r#"(condition-case err
         (get-buffer-create "")
       (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Empty string for buffer name is not allowed\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `completion-flex-try-completion` (`lisp/minibuffer.el:5020-5042`)
/// calls `completion--flex-all-completions-1`, which `propertize`s each
/// candidate with `'flex-cost` then `'flex-matches`
/// (`lisp/minibuffer.el:5014-5017`).  `text-properties-at` therefore
/// returns that plist order on the merged try-completion string.
#[test]
fn oracle_completion_flex_try_completion_property_order() {
    let form = r#"(text-properties-at 0
         (car (completion-flex-try-completion
               "fb" '("foo-bar" "fbar") nil 2)))"#;
    let expect = expect_test::expect![[r#""OK (flex-cost 65 flex-matches (0 4))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 `lisp/minibuffer.el` has no
/// `completion--flex-score-last-md` variable.  `boundp` of that name
/// is therefore nil after `--batch -Q`.
#[test]
fn oracle_completion_flex_score_last_md_is_unbound() {
    let form = r#"(boundp 'completion--flex-score-last-md)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `treesit-auto-install-grammar` is a defcustom whose standard
/// value is `ask` (`lisp/treesit.el:5798`).  After `(require 'treesit)`
/// the attested oracle therefore returns `ask`.
#[test]
fn oracle_treesit_auto_install_grammar_defaults_to_ask() {
    let form = r#"(progn
         (require 'treesit)
         treesit-auto-install-grammar)"#;
    let expect = expect_test::expect![[r#""OK ask""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU initializes `emacsclient-program-name` to `"emacsclient"`
/// (`src/callproc.c:2193-2199`).
#[test]
fn oracle_emacsclient_program_name_matches_gnu() {
    let form = r#"emacsclient-program-name"#;
    let expect = expect_test::expect![[r#""OK \"emacsclient\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU initializes `command-line-max-length` to
/// `sysconf (_SC_ARG_MAX) / 4` (`src/callproc.c:2246-2252`).
/// The attested oracle on this host reports 626432.
#[test]
fn oracle_command_line_max_length_matches_gnu() {
    let form = r#"command-line-max-length"#;
    let expect = expect_test::expect![[r#""OK 626432""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `multiple-command-partition-arguments` splits ARGUMENTS so each
/// invocation stays within `command-line-max-length`
/// (`lisp/subr.el:5158-5218`).  One thousand 800-character arguments
/// exceed the attested oracle's limit, so GNU returns two partitions.
#[test]
fn oracle_multiple_command_partition_arguments_splits_at_gnu_limit() {
    let form = r#"(length
         (multiple-command-partition-arguments
          "echo"
          (make-list 1000 (make-string 800 ?a))))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `files.el` defines `set-auto-mode--find-matching-alist-entry`
/// and uses it from `set-auto-mode--apply-alist`
/// (`lisp/files.el:3509-3546`, `lisp/files.el:3569-3570`).
#[test]
fn oracle_set_auto_mode_find_matching_alist_entry_is_fbound() {
    let form = r#"(fboundp 'set-auto-mode--find-matching-alist-entry)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
