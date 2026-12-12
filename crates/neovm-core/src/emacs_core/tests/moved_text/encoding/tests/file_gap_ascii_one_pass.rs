//! The pure-ASCII file-gap fast branch must build the text in ONE pass:
//! the EOL rewrite fused with the copy, the character count taken from the
//! produced byte length (GNU `decode_coding_gap`, src/coding.c:7930-7999).
//! These are internal cost/shape rows, not GNU-oracle rows; the oracle rows
//! for the same path live in `neovm-oracle-tests/src/coding/`.
use neovm_eval::emacs_core::eval::Context;
use neovm_text::encoding::{
    DecodedFileBytes, FileDecodeTarget, RuntimeCodingSystem, decode_file_bytes_in_context,
};
use neovm_value::intern::intern;

fn walk_counter() -> usize {
    neovm_value::emacs_char::position_conversion_walked_bytes_for_test()
}

fn destination(eval: &mut Context, multibyte: bool, name: &str) -> neovm_edit::buffer::BufferId {
    let id = eval.edit.buffers.create_buffer(name);
    eval.set_current_buffer_unrecorded(id)
        .expect("destination current");
    eval.edit
        .buffers
        .set_buffer_multibyte_flag(id, multibyte)
        .expect("destination multibyte flag");
    id
}

fn decode_visit(
    eval: &mut Context,
    bytes: &[u8],
    coding: &str,
    id: neovm_edit::buffer::BufferId,
) -> DecodedFileBytes {
    decode_file_bytes_in_context(
        eval,
        bytes,
        RuntimeCodingSystem::from_symbol(intern(coding)),
        FileDecodeTarget::Visit(id),
    )
    .expect("file-gap decode")
}

#[test]
fn ascii_file_gap_multibyte_destination_does_not_walk_the_payload() {
    let mut eval = crate::test_utils::new_context();
    let id = destination(&mut eval, true, " *afg-one-pass-multibyte*");
    let before = walk_counter();
    let decoded = decode_visit(&mut eval, b"a\r\nb\r\n", "utf-8-dos", id);
    let after = walk_counter();
    let DecodedFileBytes::Text {
        text,
        produced_chars,
        coding_system,
    } = decoded
    else {
        panic!("a file-gap visit returns decoded text");
    };
    assert_eq!(
        after - before,
        0,
        "the ASCII file-gap path must not walk the payload for characters"
    );
    assert!(text.is_multibyte());
    assert_eq!(text.as_bytes(), b"a\nb\n");
    assert_eq!(produced_chars, 4);
    assert_eq!(coding_system, intern("utf-8-dos"));
}

#[test]
fn ascii_file_gap_unibyte_destination_produces_its_char_count_without_a_walk() {
    let mut eval = crate::test_utils::new_context();
    let id = destination(&mut eval, false, " *afg-one-pass-unibyte*");
    let before = walk_counter();
    let decoded = decode_visit(&mut eval, b"a\rb\r", "utf-8-mac", id);
    let after = walk_counter();
    let DecodedFileBytes::Text {
        text,
        produced_chars,
        ..
    } = decoded
    else {
        panic!("a file-gap visit returns decoded text");
    };
    assert_eq!(after - before, 0, "no character walk on the ASCII path");
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), b"a\nb\n");
    assert_eq!(produced_chars, 4);
}

#[test]
fn ascii_file_gap_undecided_eol_is_still_one_pass() {
    let mut eval = crate::test_utils::new_context();
    let id = destination(&mut eval, true, " *afg-one-pass-undecided*");
    let before = walk_counter();
    let decoded = decode_visit(&mut eval, b"a\nb\n", "utf-8", id);
    let after = walk_counter();
    let DecodedFileBytes::Text { text, .. } = decoded else {
        panic!("a file-gap visit returns decoded text");
    };
    assert_eq!(after - before, 0, "no character walk on the ASCII path");
    assert_eq!(text.as_bytes(), b"a\nb\n");
}

#[test]
fn disable_ascii_optimization_refuses_the_proof_and_keeps_the_text() {
    let mut eval = crate::test_utils::new_context();
    eval.eval_str("(setq disable-ascii-optimization t)")
        .expect("disable the ASCII optimization");
    let id = destination(&mut eval, true, " *afg-proof-refused*");
    let before = walk_counter();
    let decoded = decode_visit(&mut eval, b"a\r\nb\r\n", "utf-8-dos", id);
    let after = walk_counter();
    let DecodedFileBytes::Text { text, .. } = decoded else {
        panic!("a file-gap visit returns decoded text");
    };
    assert!(
        after > before,
        "the proof is refused, so the general decoder walks the payload"
    );
    assert_eq!(text.as_bytes(), b"a\nb\n", "the text is byte-identical");
}
