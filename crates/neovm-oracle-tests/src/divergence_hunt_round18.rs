//! GNU Emacs 31.1 parity for Round 18 functional behavioral divergences.
//!
//! Round 18 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `local-variable-if-set-p` returns t for a `BUFFER_OBJFWD` variable
/// (`src/data.c:2493-2495`).  `buffer-undo-list` is such a slot
/// (`src/buffer.c:4724`).
#[test]
fn oracle_buffer_undo_list_is_local_if_set() {
    let form = r#"(local-variable-if-set-p 'buffer-undo-list)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make-process` checks that the child can change to the current
/// directory before starting (`src/process.c:1853-1857`).  That check uses
/// `get_current_directory`, which signals `file-missing` when the directory
/// is inaccessible (`src/callproc.c:185-186`).
#[test]
fn oracle_start_process_rejects_missing_default_directory() {
    let form = r#"(let ((default-directory "/no/such/r18dir/"))
  (condition-case e
      (let ((p (start-process "r18md" nil "true")))
        (prog1 (processp p) (delete-process p)))
    (error e)))"#;
    let expect = expect_test::expect![[r#""OK (file-missing \"Setting current directory\" \"No such file or directory\" \"/no/such/r18dir/\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU searches `exec-path` for a relative program name and reports a
/// missing program with `report_file_error` (`src/process.c:2028-2038`).
/// An empty program name takes that search path.
#[test]
fn oracle_start_process_rejects_empty_program_name() {
    let form = r#"(condition-case e
    (let ((p (start-process "r18e2" nil "")))
      (prog1 p (when (processp p) (delete-process p))))
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (file-error \"Searching for program\" \"Is a directory\" \"\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make-process` reads the program from the car of `:command` and
/// type-checks it only when that car is non-nil (`src/process.c:1862-1867`).
/// A command list whose car is nil therefore creates a process.
#[test]
fn oracle_make_process_accepts_nil_command_program() {
    let form = r#"(condition-case e
    (let ((p (make-process :name "r18nilcmd" :command '(nil))))
      (prog1 (list (processp p) (process-command p))
        (when (processp p) (delete-process p))))
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (t (nil))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `define-coding-system-internal` rejects an unknown `:coding-type`
/// with `"Invalid coding system type"` (`src/coding.c:11439-11441`).
#[test]
fn oracle_define_coding_system_rejects_unknown_coding_type() {
    let form = r#"(condition-case e
    (define-coding-system 'r18bad "x" :mnemonic ?X :coding-type 'no-such)
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid coding system type: no-such\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `define-charset` requires one of `:code-offset`, `:map`, or
/// `:parents` (`lisp/international/mule.el:96-97`).  The internal
/// definition signals when none of those attributes is present
/// (`src/charset.c:1100-1101`).
#[test]
fn oracle_define_charset_requires_code_offset_map_or_parents() {
    let form = r#"(condition-case e
    (define-charset 'r18ch "d" :code-space [0 127] :dimension 1)
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (error \"None of :code-offset, :map, :parents are specified\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `define-coding-system-internal` checks a `:coding-type ccl`
/// decoder with `CHECK_CCL_PROGRAM` (`src/coding.c:11177-11178`,
/// `src/ccl.h:82-85`).  A nil decoder signals `wrong-type-argument`.
#[test]
fn oracle_define_coding_system_rejects_nil_ccl_decoder() {
    let form = r#"(condition-case e
    (define-coding-system 'r18ccl "x" :mnemonic ?X :coding-type 'ccl
                          :ccl-decoder nil :ccl-encoder nil)
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument cclp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}
