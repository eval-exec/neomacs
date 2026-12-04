//! Shared coding specs preserve alias, attribute and actual-symbol identity.
//!
//! GNU Emacs 31.1 a360712c9d source contract: coding.c creates new attrs/specs
//! at 10998-11004 and 11457-11495; aliases share the selected spec and append
//! at 11581-11618; base and aliases read the spec at 11621-11664. The EQ hash
//! uses the original symbol, including uninterned symbols. Active decoder
//! setup and current name-slot attrs are distinct (coding.h:168-197).

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn oracle_coding_registry_builtin_name_alias_binding() {
    let form = r##"(condition-case err (progn
(defun registry-context-run (coding)
  (with-temp-buffer
    (let ((coding-system-for-read coding)
          (coding-system-for-write 'no-conversion))
      (let ((status (call-process "sh" nil t nil "-c"
                        "printf '\\357\\273\\277\\303\\251\\r\\n'")))
        (list status (string-to-list (buffer-string))
              last-coding-system-used
              (coding-system-base last-coding-system-used))))))
(define-coding-system 'registry-context-plain "d"
  :coding-type 'utf-8 :mnemonic ?P :bom nil :eol-type 'dos)
(define-coding-system 'registry-context-sig "d"
  :coding-type 'utf-8 :mnemonic ?S :bom t :eol-type 'dos)
(let ((before (registry-context-run 'utf-8-dos)))
  (define-coding-system-alias 'utf-8-dos 'registry-context-sig)
  (list before (check-coding-system 'utf-8-dos) (coding-system-base 'utf-8-dos)
        (registry-context-run 'utf-8-dos)))) (error (list :error (car err) (cdr err))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[
            r##""OK ((0 (65279 233 10) utf-8-dos utf-8) utf-8-dos registry-context-sig (0 (233 10) utf-8-dos registry-context-sig))""##
        ]],
    );
}

#[test]
fn oracle_coding_registry_exact_suffix_definition_metadata() {
    let form = r##"(progn
  (define-coding-system 'registry-exact-control "control"
    :coding-type 'utf-8 :mnemonic ?C :bom nil :eol-type 'dos)
  (define-coding-system 'utf-8-dos "exact suffix-looking definition"
    :coding-type 'utf-8 :mnemonic ?S :bom t :eol-type 'dos)
  (list (coding-system-base 'utf-8-dos)
        (coding-system-get 'utf-8-dos :name)
        (coding-system-get 'utf-8-dos :bom)
        (coding-system-eol-type 'utf-8-dos)))"##;
    assert_oracle_parity_expect(form, expect![[r##""OK (utf-8-dos utf-8-dos t 1)""##]]);
}

#[test]
fn oracle_coding_registry_alias_list_identity_held_append() {
    let form = r##"(condition-case err (progn
(defun registry-context-run (coding)
  (with-temp-buffer
    (let ((coding-system-for-read coding)
          (coding-system-for-write 'no-conversion))
      (let ((status (call-process "sh" nil t nil "-c"
                        "printf '\\357\\273\\277\\303\\251\\r\\n'")))
        (list status (string-to-list (buffer-string))
              last-coding-system-used
              (coding-system-base last-coding-system-used))))))
(define-coding-system 'registry-context-plain "d"
  :coding-type 'utf-8 :mnemonic ?P :bom nil :eol-type 'dos)
(define-coding-system 'registry-context-sig "d"
  :coding-type 'utf-8 :mnemonic ?S :bom t :eol-type 'dos)
(define-coding-system-alias 'registry-first 'registry-context-plain)
(let* ((held (coding-system-aliases 'registry-context-plain))
       (same-before (eq held (coding-system-aliases 'registry-first))))
 (define-coding-system-alias 'registry-second 'registry-context-plain)
 (list same-before
       (eq held (coding-system-aliases 'registry-context-plain))
       (eq held (coding-system-aliases 'registry-first))
       (eq held (coding-system-aliases 'registry-second))
       held (coding-system-aliases 'registry-context-plain)))) (error (list :error (car err) (cdr err))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[
            r##""OK (t t t t (registry-context-plain registry-first registry-second) (registry-context-plain registry-first registry-second))""##
        ]],
    );
}

#[test]
fn oracle_coding_registry_old_spec_property_after_redefinition() {
    let form = r##"(condition-case err (progn
(defun registry-context-run (coding)
  (with-temp-buffer
    (let ((coding-system-for-read coding)
          (coding-system-for-write 'no-conversion))
      (let ((status (call-process "sh" nil t nil "-c"
                        "printf '\\357\\273\\277\\303\\251\\r\\n'")))
        (list status (string-to-list (buffer-string))
              last-coding-system-used
              (coding-system-base last-coding-system-used))))))
(define-coding-system 'registry-context-plain "d"
  :coding-type 'utf-8 :mnemonic ?P :bom nil :eol-type 'dos)
(define-coding-system 'registry-context-sig "d"
  :coding-type 'utf-8 :mnemonic ?S :bom t :eol-type 'dos)
(define-coding-system-alias 'registry-old-alias 'registry-context-plain)
(coding-system-put 'registry-context-plain :registry-prop 'old)
(define-coding-system 'registry-context-plain "new spec"
 :coding-type 'utf-8 :mnemonic ?S :bom t :eol-type 'dos)
(coding-system-put 'registry-old-alias :registry-prop 'retained)
(list (coding-system-get 'registry-context-plain :registry-prop)
      (coding-system-get 'registry-old-alias :registry-prop)
      (coding-system-base 'registry-old-alias))) (error (list :error (car err) (cdr err))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (nil retained registry-context-plain)""##]],
    );
}

#[test]
fn oracle_coding_registry_active_process_hook_redefinition() {
    let form = r##"(condition-case err
 (progn
  (defvar registry-live-log nil)
  (defun registry-live-old (len) (setq registry-live-log (append registry-live-log '(old))) len)
  (defun registry-live-new (len) (setq registry-live-log (append registry-live-log '(new))) len)
  (define-coding-system 'registry-live "old" :coding-type 'utf-8 :mnemonic ?O :bom nil :eol-type 'dos :post-read-conversion 'registry-live-old)
  (let ((buf (generate-new-buffer " *registry-live*")) (process-connection-type nil) proc)
   (unwind-protect
    (progn
     (setq proc (start-process "registry-live" buf "sh" "-c" "read x; printf '\\303\\251\\r\\n'; read y; printf '\\303\\251\\r\\n'"))
     (set-process-query-on-exit-flag proc nil)
     (set-process-sentinel proc 'ignore)
     (set-process-coding-system proc 'registry-live 'no-conversion)
     (process-send-string proc "one\n")
     (let ((limit 30))
      (while (and (> limit 0) (< (with-current-buffer buf (buffer-size)) 2))
       (setq limit (1- limit)) (accept-process-output proc 0.1)))
     (let ((first (list (with-current-buffer buf (string-to-list (buffer-string))) (copy-sequence registry-live-log))))
      (define-coding-system 'registry-live "new" :coding-type 'utf-8 :mnemonic ?N :bom nil :eol-type 'dos :post-read-conversion 'registry-live-new)
      (process-send-string proc "two\n")
      (let ((limit 30))
       (while (and (> limit 0) (< (with-current-buffer buf (buffer-size)) 4))
        (setq limit (1- limit)) (accept-process-output proc 0.1)))
      (list first (with-current-buffer buf (string-to-list (buffer-string))) registry-live-log)))
    (when (and proc (process-live-p proc)) (delete-process proc))
    (kill-buffer buf))))
 (error (list :error (car err) (cdr err))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (((233 10) (old)) (233 10 233 10) (old new))""##]],
    );
}

#[test]
fn oracle_coding_registry_uninterned_builtin_spelling() {
    let form = r##"(progn
(defun registry-identity-check (s)
 (condition-case err (list :ok (eq (check-coding-system s) s))
  (error (list :error (car err) (eq (cadr err) s)))))
(let ((original 'utf-8) (namesake (make-symbol "utf-8")))
 (list (eq original namesake)
       (coding-system-p nil) (registry-identity-check nil)
       (coding-system-p original) (registry-identity-check original)
       (coding-system-p namesake) (registry-identity-check namesake))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (nil t (:ok t) t (:ok t) nil (:error coding-system-error t))""##]],
    );
}

#[test]
fn oracle_coding_registry_define_uninterned_custom_symbol() {
    let form = r##"(progn
(defun registry-identity-check (s)
 (condition-case err (list :ok (eq (check-coding-system s) s))
  (error (list :error (car err) (eq (cadr err) s)))))
(let* ((original (make-symbol "registry-identity-custom"))
       (namesake (intern "registry-identity-custom"))
       (before (list (coding-system-p original) (coding-system-p namesake))))
 (define-coding-system original "private symbol"
                   :coding-type 'utf-8 :mnemonic ?I :bom nil :eol-type 'dos)
  (list (eq original namesake) before
        (coding-system-p original) (registry-identity-check original)
        (coding-system-p namesake) (registry-identity-check namesake)
        (eq (coding-system-base original) original)
        (eq (car (coding-system-aliases original)) original))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (nil (nil nil) t (:ok t) nil (:error coding-system-error t) t t)""##]],
    );
}

#[test]
fn oracle_coding_registry_duplicate_aliases_append() {
    let form = r##"(progn
  (define-coding-system 'registry-duplicates "fixed EOL"
    :coding-type 'utf-8 :mnemonic ?D :eol-type 'dos)
  (define-coding-system-alias 'registry-duplicate 'registry-duplicates)
  (define-coding-system-alias 'registry-duplicate 'registry-duplicates)
  (coding-system-aliases 'registry-duplicates))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (registry-duplicates registry-duplicate registry-duplicate)""##]],
    );
}

#[test]
fn oracle_coding_registry_uninterned_process_result_identity() {
    let form = r##"(let ((coding (make-symbol "registry-io-private"))
                 (namesake (intern "registry-io-private")))
  (define-coding-system coding "private" :coding-type 'utf-8 :mnemonic ?I
    :bom nil :eol-type 'dos)
  (with-temp-buffer
    (let ((coding-system-for-read coding) (coding-system-for-write 'no-conversion))
      (list (call-process "sh" nil t nil "-c" "printf '\\303\\251\\r\\n'")
        (string-to-list (buffer-string))
        (eq last-coding-system-used coding)
        (eq last-coding-system-used namesake)
        (eq (coding-system-base last-coding-system-used) coding)))))"##;
    assert_oracle_parity_expect(form, expect![[r##""OK (0 (233 10) t nil t)""##]]);
}

#[test]
fn oracle_coding_registry_nil_queries_use_operation_specific_rules() {
    let form = r##"(progn
  (define-coding-system 'registry-nil-target "fixed DOS" :coding-type 'utf-8
    :mnemonic ?N :bom nil :eol-type 'dos :for-unibyte nil)
  (let ((held (coding-system-aliases 'registry-nil-target)))
    (define-coding-system-alias 'no-conversion 'registry-nil-target)
    (list (coding-system-base nil) (coding-system-base 'no-conversion)
          (eq held (coding-system-aliases nil))
          (coding-system-get nil :name) (coding-system-eol-type nil))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (no-conversion registry-nil-target t registry-nil-target 1)""##]],
    );
}

// GNU coding.c:5972-6011 selects the stored EOL vector element and keeps
// a fixed coding argument intact, including an uninterned symbol.
#[test]
fn oracle_coding_registry_write_eol_uses_stored_subsidiaries_and_symbols() {
    let form = r##"(let ((file (make-temp-file "registry-inherit-eol"))
      (fixed (make-symbol "utf-8")))
  (unwind-protect
      (progn
        (define-coding-system fixed "exact fixed symbol"
          :coding-type 'utf-8 :mnemonic ?F :eol-type 'unix)
        (list
         (with-temp-buffer
           (insert "x\n")
           (let ((coding-system-for-write 'koi8-r))
             (write-region nil nil file nil 'silent))
           last-coding-system-used)
         (with-temp-buffer
           (insert "x\n")
           (let ((coding-system-for-write fixed))
             (write-region nil nil file nil 'silent))
           (list (eq last-coding-system-used fixed)
                 (eq last-coding-system-used 'utf-8)))))
    (delete-file file)))"##;
    assert_oracle_parity_expect(form, expect![[r##""OK (cyrillic-koi8-unix (t nil))""##]]);
}
