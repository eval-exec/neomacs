//! GNU parity for the change hooks around coding conversions that insert into a buffer.
use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

include!("change_hook_contract.rs");

fn attested(ok: &'static str) -> expect_test::Expect {
    // `assert_oracle_parity_expect` compares the Debug form of the transcript.
    expect_test::Expect {
        position: expect_test::Position {
            file: file!(),
            line: line!(),
            column: column!(),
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
