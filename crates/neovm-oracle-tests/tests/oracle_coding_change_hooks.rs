//! GNU parity for the change hooks around coding conversions that insert into a buffer.
use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

include!("change_hook_contract.rs");

/// The expectation's source position is the call site. `file!` inside this
/// function is the helper itself, and `expect_test` refresh rewrites the
/// expectation it finds at `position`.
#[track_caller]
fn attested(ok: &'static str) -> expect_test::Expect {
    let caller = std::panic::Location::caller();
    // `assert_oracle_parity_expect` compares the Debug form of the transcript.
    expect_test::Expect {
        position: expect_test::Position {
            file: caller.file(),
            line: caller.line(),
            column: caller.column(),
        },
        data: Box::leak(format!("{ok:?}").into_boxed_str()),
        indent: false,
    }
}

#[test]
fn coding_string_into_buffer_runs_change_hooks() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        CODING_STRING_BUFFER_HOOKS,
        attested(CODING_STRING_BUFFER_HOOKS_OK),
    );
}

#[test]
fn deactivate_mark_from_caller_on_decode_into_other_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        DEACTIVATE_MARK_DECODE_OTHER,
        attested(DEACTIVATE_MARK_OTHER_OK),
    );
}

#[test]
fn deactivate_mark_from_caller_on_encode_into_other_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        DEACTIVATE_MARK_ENCODE_OTHER,
        attested(DEACTIVATE_MARK_OTHER_OK),
    );
}

#[test]
fn region_decode_into_other_buffer_keeps_previous_coding_system_in_hook() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        REGION_DECODE_OTHER_CODING,
        attested(REGION_DECODE_OTHER_CODING_OK),
    );
}

#[test]
fn region_encode_into_other_buffer_keeps_previous_coding_system_in_hook() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        REGION_ENCODE_OTHER_CODING,
        attested(REGION_ENCODE_OTHER_CODING_OK),
    );
}

#[test]
fn region_decode_into_read_only_buffer_keeps_previous_coding_system() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        REGION_DECODE_OTHER_READONLY,
        attested(REGION_DECODE_OTHER_READONLY_OK),
    );
}

#[test]
fn region_encode_into_read_only_buffer_restores_the_caller() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        REGION_ENCODE_OTHER_READONLY,
        attested(REGION_ENCODE_OTHER_READONLY_OK),
    );
}

#[test]
fn string_decode_into_read_only_buffer_leaves_the_destination_current() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        STRING_DECODE_OTHER_READONLY,
        attested(STRING_DECODE_OTHER_READONLY_OK),
    );
}

#[test]
fn mule_decode_into_read_only_buffer_leaves_the_destination_current() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        MULE_DECODE_OTHER_READONLY,
        attested(MULE_DECODE_OTHER_READONLY_OK),
    );
}

#[test]
fn deactivate_mark_follows_the_buffer_an_after_change_hook_selects_on_decode() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        DEACTIVATE_MARK_SWITCH_DECODE,
        attested(DEACTIVATE_MARK_SWITCH_DECODE_OK),
    );
}

#[test]
fn deactivate_mark_returns_to_the_destination_on_encode_after_a_switch() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        DEACTIVATE_MARK_SWITCH_ENCODE,
        attested(DEACTIVATE_MARK_SWITCH_ENCODE_OK),
    );
}

#[test]
fn latin1_decode_into_other_buffer_keeps_charset_across_a_collecting_hook() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        GC_LATIN1_OTHER_BUFFER,
        attested(GC_LATIN1_OTHER_BUFFER_OK),
    );
}

#[test]
fn coding_string_after_hook_sees_point_at_insertion() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // insert_from_gap does not advance PT (insdel.c:1197). Attested on the
    // pinned oracle: after-hook point is 2, not the end of the insertion.
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
             (insert "<>")
             (goto-char 2)
             (let (log)
               (add-hook 'after-change-functions
                         (lambda (b e l) (push (list 'after b e l (point)) log)) nil t)
               (decode-coding-string "h\303\251 " 'utf-8 nil (current-buffer))
               (reverse log)))"#,
        expect_test::expect![[r#""OK ((after 2 5 0 2))""#]],
    );
}

#[test]
fn coding_string_empty_insertion_runs_hooks_and_read_only_barfs() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
             (insert "<>")
             (goto-char 2)
             (let (log)
               (add-hook 'before-change-functions
                         (lambda (b e) (push (list 'before b e) log)) nil t)
               (add-hook 'after-change-functions
                         (lambda (b e l) (push (list 'after b e l) log)) nil t)
               (list (progn
                       (decode-coding-string "" 'utf-8 nil (current-buffer))
                       (list (reverse log) (point)))
                     (progn
                       (setq buffer-read-only t
                             last-coding-system-used 'sentinel
                             log nil)
                       (condition-case err
                           (decode-coding-string "" 'utf-8 nil (current-buffer))
                         (error (list (car err) log last-coding-system-used)))))))"#,
        expect_test::expect![[
            r#""OK ((((before 2 2) (after 2 2 0)) 2) (buffer-read-only nil sentinel))""#
        ]],
    );
}

#[test]
fn coding_string_hooks_see_previous_coding_system_and_mark_stays() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
             (insert "<>")
             (goto-char 2)
             (setq last-coding-system-used 'sentinel)
             (let (seen)
               (add-hook 'before-change-functions
                         (lambda (b e)
                           (setq seen (cons (list 'before last-coding-system-used) seen)))
                         nil t)
               (add-hook 'after-change-functions
                         (lambda (b e l)
                           (setq seen (cons (list 'after last-coding-system-used) seen)))
                         nil t)
               (decode-coding-string "h\303\251" 'utf-8 nil (current-buffer))
               (list (reverse seen) last-coding-system-used)))"#,
        expect_test::expect![[r#""OK (((before sentinel) (after sentinel)) utf-8)""#]],
    );
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
             (insert "abcd")
             (transient-mark-mode 1)
             (set-mark 1)
             (setq deactivate-mark nil)
             (encode-coding-string "x" 'utf-8 nil (current-buffer))
             (list deactivate-mark
                   (local-variable-p 'deactivate-mark)
                   (buffer-local-value 'deactivate-mark (current-buffer))))"#,
        expect_test::expect![[r#""OK (nil t nil)""#]],
    );
}

#[test]
fn coding_string_before_hook_relocates_the_insertion() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // dst_pos is PT after prepare_to_modify_buffer (coding.c:8153). A
    // before-hook that moves point chooses the insertion, and GNU keeps it.
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
             (insert "<>")
             (goto-char 2)
             (let (log)
               (add-hook 'before-change-functions
                         (lambda (b e) (goto-char (point-max))) nil t)
               (add-hook 'after-change-functions
                         (lambda (b e l) (push (list b e (point)) log)) nil t)
               (decode-coding-string "ab" 'utf-8 nil (current-buffer))
               (list (reverse log) (point) (buffer-string))))"#,
        expect_test::expect![[r#""OK (((3 5 3)) 3 \"<>ab\")""#]],
    );
}

#[test]
fn deactivate_mark_cons_survives_a_collecting_hook_on_six_doors() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        GC_DEACTIVATE_MARK_SIX_DOORS,
        attested(GC_DEACTIVATE_MARK_SIX_DOORS_OK),
    );
}

#[test]
fn region_coding_cons_survives_a_collecting_post_read() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        GC_REGION_CODING_ACROSS_POST_READ,
        attested(GC_REGION_CODING_ACROSS_POST_READ_OK),
    );
}

#[test]
fn in_place_coding_hooks_see_the_previous_coding_system_and_mark() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(IN_PLACE_CODING_HOOKS, attested(IN_PLACE_CODING_HOOKS_OK));
}

#[test]
fn in_place_encode_keeps_a_before_change_insert_inside_the_region() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        IN_PLACE_ENCODE_KEEPS_HOOK_INSERT,
        attested(IN_PLACE_ENCODE_KEEPS_HOOK_INSERT_OK),
    );
}

#[test]
fn in_place_mule_decode_hooks_see_the_previous_coding_system_and_mark() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        IN_PLACE_MULE_DECODE_HOOKS,
        attested(IN_PLACE_MULE_DECODE_HOOKS_OK),
    );
}

#[test]
fn in_place_post_read_sees_t_and_the_caller_mark_is_restored() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        IN_PLACE_POST_READ_MARK_ORDER,
        attested(IN_PLACE_POST_READ_MARK_ORDER_OK),
    );
}

#[test]
fn before_change_switch_insert_edits_the_hook_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(SWITCH_HOOK_INSERT, attested(SWITCH_HOOK_INSERT_OK));
}

#[test]
fn before_change_switch_upcase_region_edits_the_hook_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(SWITCH_HOOK_UPCASE, attested(SWITCH_HOOK_UPCASE_OK));
}

#[test]
fn before_change_switch_transpose_regions_edits_the_hook_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(SWITCH_HOOK_TRANSPOSE, attested(SWITCH_HOOK_TRANSPOSE_OK));
}

#[test]
fn before_change_switch_erase_buffer_edits_the_hook_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(SWITCH_HOOK_ERASE, attested(SWITCH_HOOK_ERASE_OK));
}

#[test]
fn before_change_switch_replace_match_edits_the_hook_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        SWITCH_HOOK_REPLACE_MATCH,
        attested(SWITCH_HOOK_REPLACE_MATCH_OK),
    );
}

#[test]
fn before_change_switch_insert_file_contents_replace_edits_the_hook_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        SWITCH_HOOK_INSERT_FILE,
        attested(SWITCH_HOOK_INSERT_FILE_OK),
    );
}

#[test]
fn insert_file_contents_post_read_keeps_deactivate_mark_nil() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        INSERT_FILE_POST_READ_MARK,
        attested(INSERT_FILE_POST_READ_MARK_OK),
    );
}

#[test]
fn in_place_encode_pre_write_runs_delete_hooks_before_the_hook() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        IN_PLACE_ENCODE_PRE_WRITE_HOOKS,
        attested(IN_PLACE_ENCODE_PRE_WRITE_HOOKS_OK),
    );
}

#[test]
fn post_read_error_leaves_destination_deactivate_mark() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        POST_READ_ERROR_LEAVES_DESTINATION_MARK,
        attested(POST_READ_ERROR_LEAVES_DESTINATION_MARK_OK),
    );
}

#[test]
fn post_read_error_in_place_emacs_mule_leaves_deactivate_mark() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        POST_READ_ERROR_IN_PLACE_MULE_MARK,
        attested(POST_READ_ERROR_IN_PLACE_MULE_MARK_OK),
    );
}

#[test]
fn post_read_after_change_switch_inserts_in_the_current_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        POST_READ_AFTER_SWITCH_INSERTS_IN_THE_CURRENT_BUFFER,
        attested(POST_READ_AFTER_SWITCH_INSERTS_IN_THE_CURRENT_BUFFER_OK),
    );
}

#[test]
fn other_buffer_encode_and_decode_relocate_after_before_change() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        OTHER_BUFFER_CODING_RELOCATION,
        attested(OTHER_BUFFER_CODING_RELOCATION_OK),
    );
}
