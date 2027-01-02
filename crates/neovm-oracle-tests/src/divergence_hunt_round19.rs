//! GNU Emacs 31.1 parity for Round 19 functional behavioral divergences.
//!
//! Round 19 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `rename-buffer` signals `"Buffer name `%s' is in use"`
/// (`src/buffer.c:1711`).  With the default `curve` quoting style the
/// printed error uses curved quotes.
#[test]
fn oracle_rename_buffer_reports_curved_quotes_when_name_in_use() {
    let form = r#"(let ((b (generate-new-buffer "r19name")))
  (unwind-protect
      (with-temp-buffer
        (condition-case e (rename-buffer "r19name") (error e)))
    (kill-buffer b)))"#;
    let expect = expect_test::expect![[r#""OK (error \"Buffer name ‘r19name’ is in use\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make-overlay` rejects a dead buffer with
/// `"Attempt to create overlay in a dead buffer"` (`src/buffer.c:3638-3639`).
#[test]
fn oracle_make_overlay_rejects_dead_buffer() {
    let form = r#"(let ((b (generate-new-buffer "r19ov")))
  (kill-buffer b)
  (condition-case e (make-overlay 1 1 b) (error e)))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Attempt to create overlay in a dead buffer\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `byte-code` fetches the next opcode and signals
/// `"Invalid byte opcode"` when the opcode is unknown (`src/bytecode.c:1691-1692`).
/// An empty bytecode string reaches that path with opcode 0 at pointer 0.
#[test]
fn oracle_byte_code_empty_string_signals_invalid_opcode() {
    let form = r#"(condition-case e (byte-code "" [] 1) (error e))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid byte opcode: op=0, ptr=0\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make-process` reads a program only when `:command` is a cons
/// (`src/process.c:1862-1867`).  A non-cons command such as `"true"` leaves
/// the program nil, and with a non-nil `coding-system-for-read` GNU skips
/// the later `list_length` walk (`src/process.c:1958-1961`) and creates the
/// process.
#[test]
fn oracle_make_process_accepts_string_command_when_coding_is_set() {
    let form = r#"(let ((coding-system-for-read 'utf-8-unix)
      (coding-system-for-write 'utf-8-unix))
  (condition-case e
      (let ((p (make-process :name "r19strcmd" :command "true")))
        (prog1 (list (processp p) (process-command p))
          (when (processp p) (delete-process p))))
    (error e)))"#;
    let expect = expect_test::expect![[r#""OK (t \"true\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `define-coding-system-internal` accepts a `:coding-type utf-16`
/// `:bom` only when it is nil, t, or a cons of coding systems
/// (`src/coding.c:11224-11231`).  A non-nil symbol signals `consp`.
#[test]
fn oracle_define_coding_system_rejects_non_cons_utf16_bom() {
    let form = r#"(condition-case e
    (define-coding-system 'r19bom "x" :mnemonic ?X :coding-type 'utf-16
                          :bom 'nope)
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nope)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `define-charset-internal` checks `:dimension` with
/// `check_integer_range` against 1..4 (`src/charset.c:891-893`).
#[test]
fn oracle_define_charset_rejects_dimension_outside_one_to_four() {
    let form = r#"(condition-case e
    (define-charset 'r19dim "d" :dimension 9 :code-space [0 127] :code-offset 0)
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (args-out-of-range 9 1 4)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `define-charset` with a `:map` filename loads that map
/// (`src/charset.c:487-494`).  A missing map file signals `file-missing`.
#[test]
fn oracle_define_charset_loads_map_file() {
    let form = r#"(condition-case e
    (define-charset 'r19map "d" :dimension 1 :code-space [0 127]
                    :map "/no/such/r19.map")
  (error e))"#;
    let expect = expect_test::expect![[
        r#""OK (file-missing \"Loading charset map\" \"No such file or directory\" \"/no/such/r19.map\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
