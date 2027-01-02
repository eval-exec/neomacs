//! GNU Emacs 31.1 parity for Round 20 functional behavioral divergences.
//!
//! Round 20 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `move-overlay` rejects a dead buffer with
/// `"Attempt to move overlay to a dead buffer"` (`src/buffer.c:3705-3706`).
#[test]
fn oracle_move_overlay_rejects_dead_buffer() {
    let form = r#"(let ((b (generate-new-buffer "r20mob")))
  (with-temp-buffer
    (insert "ab")
    (let ((o (make-overlay 1 2)))
      (kill-buffer b)
      (condition-case e (move-overlay o 1 2 b) (error e)))))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Attempt to move overlay to a dead buffer\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `re--describe-compiled` requires a string regexp
/// (`src/search.c:3381`).  A nil regexp signals `stringp`.
#[test]
fn oracle_re_describe_compiled_rejects_nil_regexp() {
    let form = r#"(condition-case e (re--describe-compiled nil) (error e))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument stringp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internal--define-uninitialized-variable` reads the argument as a
/// symbol without a `symbolp` check (`src/eval.c:897-914`) and returns nil.
#[test]
fn oracle_internal_define_uninitialized_variable_accepts_non_symbol() {
    let form = r#"(condition-case e (internal--define-uninitialized-variable "") (error e))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make-process` walks `:command` with `list_length` when
/// `coding-system-for-read` is nil (`src/process.c:1958-1961`).  A vector
/// command then signals `listp`.  The oracle harness binds coding systems,
/// so this form clears those bindings before the call.
#[test]
fn oracle_make_process_rejects_vector_command_when_coding_is_nil() {
    let form = r#"(let ((coding-system-for-read nil)
      (coding-system-for-write nil))
  (condition-case e
      (let ((p (make-process :name "r20vec" :command ["true"])))
        (prog1 (processp p)
          (when (processp p) (delete-process p))))
    (error e)))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp [\"true\"])""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `list_length` requires a proper list (`src/fns.c:115-121`).  A dotted
/// `:command` signals `listp` with the dotted tail.
#[test]
fn oracle_make_process_rejects_dotted_command() {
    let form = r#"(condition-case e
    (make-process :name "r20dot" :command '("true" . "x"))
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp \"x\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `define-coding-system-internal` accepts a `:coding-type utf-16`
/// `:endian` only when it is nil, `big`, or `little`
/// (`src/coding.c:11235-11240`).
#[test]
fn oracle_define_coding_system_rejects_invalid_utf16_endian() {
    let form = r#"(condition-case e
    (define-coding-system 'r20end "x" :mnemonic ?X :coding-type 'utf-16
                          :endian 'nope)
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid endian: nope\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `define-charset-internal` rejects an `:emacs-mule-id` in 1..128
/// (`src/charset.c:981-988`).
#[test]
fn oracle_define_charset_rejects_reserved_emacs_mule_id() {
    let form = r#"(condition-case e
    (define-charset 'r20em "d" :dimension 1 :code-space [0 127]
                    :code-offset 0 :emacs-mule-id 1)
  (error e))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid emacs-mule-id: 1\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `sxhash-eq` returns a stable hash code for the symbol `t`
/// (`src/fns.c:5610-5617`).
#[test]
fn oracle_sxhash_eq_of_t() {
    let form = r#"(sxhash-eq t)"#;
    let expect = expect_test::expect![[r#""OK 15""#]];
    assert_oracle_parity_expect(form, expect);
}
