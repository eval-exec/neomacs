//! GNU Emacs 31.1 parity for Round 7 runtime behavioral divergences.
//!
//! Round 7 records buffer, file, process, and completion forms that still
//! diverge from the attested linux-gtk3 oracle at mirror commit
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The checked-in expectations
//! are GNU's printed results from that oracle.  These tests currently fail
//! on NEO Emacs `main` because the observed results still diverge.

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

/// GNU `generate-new-buffer` obtains a name from
/// `generate-new-buffer-name` and then calls `get-buffer-create`
/// (`lisp/subr.el:5266-5270`).  An empty name therefore raises the same
/// `get-buffer-create` error (`src/buffer.c:592-593`).
#[test]
fn oracle_generate_new_buffer_rejects_empty_name() {
    let form = r#"(condition-case err
         (generate-new-buffer "")
       (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Empty string for buffer name is not allowed\")""#]];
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

/// GNU `after-find-file` runs `find-file-hook` (`lisp/files.el:2907`,
/// `lisp/files.el:2979`).  The dumped linux-gtk3 oracle starts with
/// `vc-refresh-state` (`lisp/vc/vc-hooks.el:1015`) and
/// `epa-file-find-file-hook` (`lisp/epa-hook.el:114`).
#[test]
fn oracle_find_file_hook_default_members() {
    let form = r#"find-file-hook"#;
    let expect = expect_test::expect![[r#""OK (vc-refresh-state epa-file-find-file-hook)""#]];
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

/// GNU Emacs 31.1 `lisp/minibuffer.el` has no
/// `completion--flex-score-last-md` variable.  `boundp` of that name
/// is therefore nil after `--batch -Q`.
#[test]
fn oracle_completion_flex_score_last_md_is_unbound() {
    let form = r#"(boundp 'completion--flex-score-last-md)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
