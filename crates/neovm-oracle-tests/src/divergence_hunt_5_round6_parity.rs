//! GNU Emacs 31.1 parity for valid-input divergences, round 6.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `load-with-code-conversion` (`lisp/international/mule.el:314`)
/// reads a source file into a ` *load*` buffer and evaluates that
/// buffer.  `readevalloop` (`src/lread.c:2207`) binds `standard-input`
/// to the stream being read, so during a source `load` the variable is
/// that live ` *load*` buffer.
#[test]
fn oracle_source_load_binds_standard_input_to_load_buffer() {
    let form = r#"(let ((f (make-temp-file "oracle-load-si-")))
                    (unwind-protect
                        (progn
                          (write-region
                           ";;; -*- lexical-binding: t; -*-\n(setq oracle-load-si (and (bufferp standard-input) (buffer-live-p standard-input) (string-prefix-p \" *load*\" (or (buffer-name standard-input) \"\"))))\n"
                           nil f)
                          (load f nil t)
                          oracle-load-si)
                      (delete-file f)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
