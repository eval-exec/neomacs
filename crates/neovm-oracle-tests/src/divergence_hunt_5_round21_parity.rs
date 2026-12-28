//! GNU Emacs 31.1 parity for valid-input divergences, round 21.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `store_terminal_param` (`src/terminal.c:536-541`) prepends a new
/// parameter.  UTF-8 language-environment setup calls
/// `set-keyboard-coding-system` (`lisp/international/mule-cmds.el:2831-2834`),
/// which stores `keyboard-coding-saved-meta-mode`
/// (`lisp/international/mule.el:1458-1464`).  Later
/// `normal-erase-is-backspace-setup-frame` (`lisp/startup.el` and
/// `lisp/simple.el:11102-11121`) prepends `normal-erase-is-backspace`,
/// so that pair is first.
#[test]
fn oracle_terminal_parameters_start_with_erase_backspace() {
    let form = r#"(terminal-parameters)"#;
    let expect = expect_test::expect![[
        r#""OK ((normal-erase-is-backspace . 0) (keyboard-coding-saved-meta-mode t))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fterminal_parameters` (`src/terminal.c:553-563`) copies the
/// terminal alist.  After batch startup the first pair is
/// `(normal-erase-is-backspace . 0)` (`lisp/simple.el:11102-11121`,
/// `src/terminal.c:536-541`).
#[test]
fn oracle_terminal_parameters_car_is_erase_backspace() {
    let form = r#"(car (terminal-parameters))"#;
    let expect = expect_test::expect![[r#""OK (normal-erase-is-backspace . 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `set-keyboard-coding-system` stores
/// `keyboard-coding-saved-meta-mode` before the erase-backspace setup
/// (`lisp/international/mule.el:1458-1464`, `lisp/simple.el:11102-11121`).
/// Because `store_terminal_param` prepends (`src/terminal.c:536-541`),
/// that saved-meta pair is second.
#[test]
fn oracle_terminal_parameters_second_is_saved_meta_mode() {
    let form = r#"(nth 1 (terminal-parameters))"#;
    let expect = expect_test::expect![[r#""OK (keyboard-coding-saved-meta-mode t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Funify_charset` (`src/charset.c:1350-1353`) signals
/// `error ("Can't unify charset: %s", ...)` when CHARSET is not an
/// offset charset above `#x110000`.  C `error` formats through
/// `evxprintf` (`src/eval.c:2265-2287`, `src/doprnt.c:208`), which
/// applies `text-quoting-style`.  On this UTF-8 oracle the apostrophe
/// is the curved right quote.
#[test]
fn oracle_unify_charset_ascii_quotes_cant() {
    let form = r#"(condition-case err (unify-charset 'ascii) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Can’t unify charset: ascii\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Funify_charset` (`src/charset.c:1350-1353`) likewise rejects
/// `unicode`, whose code offset is below `#x110000`.  The same C
/// `error` quoting path (`src/doprnt.c:208`) curves the apostrophe.
#[test]
fn oracle_unify_charset_unicode_quotes_cant() {
    let form = r#"(condition-case err (unify-charset 'unicode) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Can’t unify charset: unicode\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_callproc` (`src/callproc.c:2240-2252`) sets
/// `command-line-max-length` to `sysconf (_SC_ARG_MAX) / 4` after
/// `main` raises `RLIMIT_STACK` for regex-emacs
/// (`src/emacs.c:1563-1623`).  On this host that value is 626432.
#[test]
fn oracle_command_line_max_length_matches_gnu_stack_arg_max() {
    let form = r#"command-line-max-length"#;
    let expect = expect_test::expect![[r#""OK 626432""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:457-458` sets `emacs-repository-branch` from
/// `emacs-repository-get-branch` while dumping.  The attested dump
/// records the detached checkout name `HEAD`.
#[test]
fn oracle_emacs_repository_branch_is_head() {
    let form = r#"emacs-repository-branch"#;
    let expect = expect_test::expect![[r#""OK \"HEAD\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `emacs-repository-get-branch` (`lisp/version.el:231-248`) asks
/// git for the branch of `source-directory`.  The attested installed
/// oracle's `source-directory` is absent, so `call-process` fails and
/// `buffer-substring` signals `wrong-type-argument`.
#[test]
fn oracle_emacs_repository_get_branch_signals_on_missing_source_directory() {
    let form = r#"(condition-case err (emacs-repository-get-branch) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (wrong-type-argument number-or-marker-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}
