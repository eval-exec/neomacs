//! Oracle parity for the buffer and point opcodes 0140..0177 whose meaning is
//! not a primitive call (src/bytecode.c:166-197).
//!
//! `Binteractive_p` (0164) is `call0 (Qinteractive_p)` (bytecode.c:1485): it
//! calls the Lisp function lisp/subr.el defines through its function cell,
//! where every other opcode in the range runs its C primitive directly.
//! `Bsave_current_buffer_OBSOLETE` (0141) is still executed, as
//! `Bsave_current_buffer` (0162) is (bytecode.c:939-942).  Each form also
//! runs with every function compiled at its first call, so the JIT's
//! dispatch of these opcodes is checked as well as the interpreter's.

use crate::common::{assert_oracle_parity_expect, assert_oracle_parity_with_env_expect};

const JIT_ENV: &[(&str, &str)] = &[("NEOVM_JIT_THRESHOLD", "1")];

/// 0164 calls `interactive-p`: the real one answers nil for a
/// non-interactive call, and a rebound one is what runs.
const INTERACTIVE_P_FORM: &str = r#"(list
  (funcall (make-byte-code '() "\164\207" [] 1))
  (progn (fset 'interactive-p (lambda () 'cell))
         (funcall (make-byte-code '() "\164\207" [] 1))))"#;

#[test]
fn oracle_bytecode_interactive_p_opcode_calls_the_function_cell() {
    let expect = expect_test::expect![[r#""OK (nil cell)""#]];
    assert_oracle_parity_expect(INTERACTIVE_P_FORM, expect);
}

#[test]
fn oracle_bytecode_interactive_p_opcode_calls_the_function_cell_under_jit() {
    let expect = expect_test::expect![[r#""OK (nil cell)""#]];
    assert_oracle_parity_with_env_expect(INTERACTIVE_P_FORM, JIT_ENV, expect);
}

/// 0141 and 0162 both save the current buffer: each body switches to
/// another buffer, then `unbind 1` (051) restores the original one, which
/// `current-buffer` (0160) returns.
const SAVE_CURRENT_BUFFER_FORM: &str = r#"(with-temp-buffer
  (let ((orig (current-buffer))
        (other (get-buffer-create "neovm--bc-other")))
    (list (eq orig (funcall (make-byte-code '() "\141\300\161\210\051\160\207" (vector other) 3)))
          (eq orig (funcall (make-byte-code '() "\162\300\161\210\051\160\207" (vector other) 3))))))"#;

#[test]
fn oracle_bytecode_obsolete_save_current_buffer_opcode_restores_the_buffer() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(SAVE_CURRENT_BUFFER_FORM, expect);
}

#[test]
fn oracle_bytecode_obsolete_save_current_buffer_opcode_restores_the_buffer_under_jit() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_with_env_expect(SAVE_CURRENT_BUFFER_FORM, JIT_ENV, expect);
}
