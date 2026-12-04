//! Runtime coding definitions and moving aliases remain authoritative in process decoding.
//!
//! GNU31.1 a360712c9d source contract: coding.c coding-system-p8598-8613,
//! check-coding-system8651-8670, define-coding-system-alias11581-11618 and
//! coding-system-aliases11650-11664. The current alias binding selects its
//! shared spec; a default-membership optimization must not cache that binding.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn oracle_process_decode_custom_coding_aliases_preserve_context() {
    let form = r##"(condition-case err (progn
(defun process-context-run (coding)
  (with-temp-buffer
    (let ((coding-system-for-read coding)
          (coding-system-for-write 'no-conversion))
      (let ((status (call-process "sh" nil t nil "-c"
                        "printf '\\357\\273\\277\\303\\251\\r\\n'")))
        (list status (string-to-list (buffer-string))
              last-coding-system-used
              (coding-system-base last-coding-system-used))))))
(define-coding-system 'process-context-plain "d"
  :coding-type 'utf-8 :mnemonic ?P :bom nil :eol-type 'dos)
(define-coding-system 'process-context-sig "d"
  :coding-type 'utf-8 :mnemonic ?S :bom t :eol-type 'dos)
(define-coding-system-alias 'process-context-alias 'process-context-plain)
(list (coding-system-p 'process-context-plain)
      (check-coding-system 'process-context-alias)
      (coding-system-base 'process-context-alias)
      (not (null (memq 'process-context-alias
                      (coding-system-aliases 'process-context-plain))))
      (process-context-run 'process-context-plain)
      (process-context-run 'process-context-alias)
      (process-context-run 'process-context-sig))) (error (list :error (car err) (cdr err))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[
            r##""OK (t process-context-alias process-context-plain t (0 (65279 233 10) process-context-plain process-context-plain) (0 (65279 233 10) process-context-alias process-context-plain) (0 (233 10) process-context-sig process-context-sig))""##
        ]],
    );
}

#[test]
fn oracle_process_decode_alias_redefinition_after_warmup() {
    let form = r##"(condition-case err (progn
(defun process-context-run (coding)
  (with-temp-buffer
    (let ((coding-system-for-read coding)
          (coding-system-for-write 'no-conversion))
      (let ((status (call-process "sh" nil t nil "-c"
                        "printf '\\357\\273\\277\\303\\251\\r\\n'")))
        (list status (string-to-list (buffer-string))
              last-coding-system-used
              (coding-system-base last-coding-system-used))))))
(define-coding-system 'process-context-plain "d"
  :coding-type 'utf-8 :mnemonic ?P :bom nil :eol-type 'dos)
(define-coding-system 'process-context-sig "d"
  :coding-type 'utf-8 :mnemonic ?S :bom t :eol-type 'dos)
(define-coding-system-alias 'process-context-moving 'process-context-plain)
(let ((before (process-context-run 'process-context-moving)))
  (define-coding-system-alias 'process-context-moving 'process-context-sig)
  (list before (coding-system-base 'process-context-moving)
        (process-context-run 'process-context-moving)))) (error (list :error (car err) (cdr err))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[
            r##""OK ((0 (65279 233 10) process-context-moving process-context-plain) process-context-sig (0 (233 10) process-context-moving process-context-sig))""##
        ]],
    );
}
