//! Constructor witnesses use the real evaluator host and codec resolution.
//! GNU coding.c:7930 requires ASCII policy, no post-read hook and no decode
//! translation table. These are constructor tests, not attested oracle runs.

use super::*;
use neovm_text::emacs_core::coding::{CodingSystemInfo, EolType};
use neovm_text::encoding::{RuntimeCodingSystem, validated_file_gap_chars_for_test};

const SOURCE: &[u8] = "abcé\n".as_bytes();

fn witness(ctx: &Context, coding: Option<&str>) -> Option<usize> {
    validated_file_gap_chars_for_test(
        ctx,
        SOURCE,
        coding.map(|name| RuntimeCodingSystem::from_symbol(intern(name))),
    )
}

fn eligible_context() -> Context {
    let ctx = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(witness(&ctx, None), Some(5), "default prefer-utf-8 witness");
    ctx
}

#[test]
fn file_gap_constructor_default_prefer_utf8_accepts_bound_complete_source() {
    let ctx = eligible_context();
    assert_eq!(
        validated_file_gap_chars_for_test(&ctx, "λé".as_bytes(), None),
        Some(2)
    );
}

#[test]
fn file_gap_constructor_declines_pure_ascii_because_nothing_rebases() {
    // The untouched-bytes proof is the REBASED UTF-8 fact: select_for_file_gap
    // attaches Complete evidence only when the undecided detector re-bases to a
    // concrete coding (read_detection.rs, the Rebase arm). Pure ASCII leaves the
    // detector Unchanged, so the evidence stays Unavailable and this proof
    // declines by construction. The ASCII gap proof (GNU decode_coding_gap's
    // shortcut, src/coding.c:7930-7999) is the proof that handles that source.
    use neovm_text::encoding::file_gap_detector_evidence_is_complete_for_test;
    let ctx = eligible_context();
    let prefer_utf8 = RuntimeCodingSystem::from_symbol(intern("prefer-utf-8"));
    assert!(
        file_gap_detector_evidence_is_complete_for_test(&ctx, "λé".as_bytes(), prefer_utf8),
        "a rebased UTF-8 source carries Complete evidence"
    );
    assert!(
        !file_gap_detector_evidence_is_complete_for_test(&ctx, b"a\r\nb\n", prefer_utf8),
        "pure ASCII re-bases nothing, so no Complete evidence exists"
    );
}

#[test]
fn file_gap_constructor_rejects_actual_decode_translation_table() {
    let mut ctx = eligible_context();
    let table = ctx
        .eval_str(
            "(let ((table (make-char-table 'translation-table nil)))\n\
               (set-char-table-range table ?a ?A) table)",
        )
        .expect("actual translation char-table");
    assert!(table.is_char_table());
    ctx.set_variable("enable-character-translation", Value::T);
    ctx.set_variable("standard-translation-table-for-decode", table);
    assert_eq!(witness(&ctx, None), None);
}

#[test]
fn file_gap_constructor_rejects_registered_post_read_hook() {
    let mut ctx = eligible_context();
    ctx.coding_systems
        .get_mut("utf-8")
        .expect("registered UTF-8")
        .post_read_conversion = Some(intern("file-gap-constructor-post-read"));
    assert_eq!(witness(&ctx, None), None);
}

#[test]
fn file_gap_constructor_rejects_disabled_ascii_optimization() {
    let mut ctx = eligible_context();
    ctx.set_variable("disable-ascii-optimization", Value::T);
    assert_eq!(witness(&ctx, None), None);
}

#[test]
fn file_gap_constructor_rejects_actual_unibyte_destination() {
    let mut ctx = eligible_context();
    let buffer = ctx
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    ctx.edit
        .buffers
        .set_buffer_multibyte_flag(buffer, false)
        .expect("live destination buffer");
    assert!(!ctx.edit.buffers.current_buffer().unwrap().get_multibyte());
    assert_eq!(witness(&ctx, None), None);
}

#[test]
fn file_gap_constructor_rejects_registered_bom_coding() {
    let ctx = eligible_context();
    assert_eq!(witness(&ctx, Some("utf-8-with-signature")), None);
}

#[test]
fn file_gap_constructor_rejects_registered_utf7_hook_codec() {
    let mut ctx = eligible_context();
    let mut info = CodingSystemInfo::new(
        "file-gap-constructor-utf7",
        "utf-8",
        'U',
        EolType::Undecided,
    );
    info.charset_list = vec![intern("unicode")];
    info.ascii_compatible_p = true;
    ctx.coding_systems.register(info);
    assert_eq!(witness(&ctx, Some("file-gap-constructor-utf7")), Some(5));
    ctx.coding_systems
        .get_mut("file-gap-constructor-utf7")
        .expect("registered otherwise-eligible UTF-8 coding")
        .post_read_conversion = Some(intern("utf-7-post-read-conversion"));
    assert_eq!(witness(&ctx, Some("file-gap-constructor-utf7")), None);
}

#[test]
fn file_gap_constructor_rejects_registered_hz_pre_write_codec() {
    let mut ctx = eligible_context();
    let mut info =
        CodingSystemInfo::new("file-gap-constructor-hz", "utf-8", 'z', EolType::Undecided);
    info.charset_list = vec![intern("ascii"), intern("chinese-gb2312")];
    info.ascii_compatible_p = true;
    // HZ dispatch recognizes this pre-write hook even without a post-read hook.
    // That isolates the codec rejection from the generic post-read guard.
    ctx.coding_systems.register(info);
    assert_eq!(witness(&ctx, Some("file-gap-constructor-hz")), Some(5));
    ctx.coding_systems
        .get_mut("file-gap-constructor-hz")
        .expect("registered otherwise-eligible UTF-8 coding")
        .pre_write_conversion = Some(intern("pre-write-encode-hz"));
    assert_eq!(witness(&ctx, Some("file-gap-constructor-hz")), None);
}

#[test]
fn file_gap_constructor_rejects_inhibited_eol_conversion() {
    let mut ctx = eligible_context();
    ctx.set_variable("inhibit-eol-conversion", Value::T);
    assert_eq!(witness(&ctx, None), None);
}
