//! GNU Emacs 31.1 parity for valid-input divergences, round 19.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `find-file-noselect` (`lisp/files.el:2545-2553`,
/// `lisp/files.el:2744-2779`) visits FILENAME through
/// `insert-file-contents`.  `Finsert_file_contents`
/// (`src/fileio.c:4259-4265`) signals `file-error` when VISIT is non-nil
/// and the file is not a regular file, so visiting `/dev/null` reports
/// `"not a regular file"`.
#[test]
fn oracle_find_file_noselect_dev_null_signals_not_regular() {
    let form = r#"(condition-case err (find-file-noselect "/dev/null") (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (file-error \"not a regular file\" \"/dev/null\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `find-file-noselect` (`lisp/files.el:2597-2601`) uses NOWARN only
/// to suppress same-file warnings.  The visit still goes through
/// `insert-file-contents` (`src/fileio.c:4259-4265`), so a non-regular
/// `/dev/null` still signals `file-error`.
#[test]
fn oracle_find_file_noselect_dev_null_nowarn_signals_not_regular() {
    let form = r#"(condition-case err (find-file-noselect "/dev/null" t) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (file-error \"not a regular file\" \"/dev/null\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `find-file-noselect` (`lisp/files.el:2756-2767`) visits a raw file
/// through `insert-file-contents-literally`.  That visit still requires a
/// regular file (`src/fileio.c:4259-4265`), so a literal visit of
/// `/dev/null` signals `file-error`.
#[test]
fn oracle_find_file_noselect_dev_null_rawfile_signals_not_regular() {
    let form = r#"(condition-case err (find-file-noselect "/dev/null" nil t) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (file-error \"not a regular file\" \"/dev/null\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finsert_file_contents` (`src/fileio.c:4259-4265`) signals
/// `file-error` when VISIT is non-nil and FILENAME is not a regular
/// file.  Visiting `/dev/null` therefore reports `"not a regular file"`.
#[test]
fn oracle_insert_file_contents_visit_dev_null_signals_not_regular() {
    let form = r#"(with-temp-buffer (condition-case err (insert-file-contents "/dev/null" t) (error err)))"#;
    let expect =
        expect_test::expect![[r#""OK (file-error \"not a regular file\" \"/dev/null\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fkeyboard_coding_system` (`src/coding.c:10757-10763`) resolves
/// TERMINAL with `decode_live_terminal` (`src/terminal.c:238-244`).  The
/// symbol `t` is not a live terminal, so the attested oracle signals
/// `wrong-type-argument`.
#[test]
fn oracle_keyboard_coding_system_rejects_non_terminal() {
    let form = r#"(condition-case err (keyboard-coding-system t) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fterminal_coding_system` (`src/coding.c:10724-10732`) likewise
/// resolves TERMINAL with `decode_live_terminal`
/// (`src/terminal.c:238-244`).  The symbol `t` is not a live terminal,
/// so the attested oracle signals `wrong-type-argument`.
#[test]
fn oracle_terminal_coding_system_rejects_non_terminal() {
    let form = r#"(condition-case err (terminal-coding-system t) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `system_process_attributes` on Linux conses `args` last
/// (`src/sysdep.c:3783-3788`), so `args` is the first key of the alist
/// returned by `Fprocess_attributes` (`src/process.c:8531-8596`).
#[test]
fn oracle_process_attributes_first_key_is_args() {
    let form = r#"(car (mapcar #'car (process-attributes (emacs-pid))))"#;
    let expect = expect_test::expect![[r#""OK args""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `system_process_attributes` on Linux conses `pmem` immediately
/// before `args` (`src/sysdep.c:3705-3708`, `src/sysdep.c:3788`), so
/// `pmem` is the second key of the alist returned by
/// `Fprocess_attributes` (`src/process.c:8531-8596`).
#[test]
fn oracle_process_attributes_second_key_is_pmem() {
    let form = r#"(nth 1 (mapcar #'car (process-attributes (emacs-pid))))"#;
    let expect = expect_test::expect![[r#""OK pmem""#]];
    assert_oracle_parity_expect(form, expect);
}
