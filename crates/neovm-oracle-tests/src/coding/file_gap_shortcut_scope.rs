//! Review regression: pinned GNU31.1 at a360712c9d; exact forms and outputs
//! attested in review-b1/b2 direct-pair artifacts before this test commit.
use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn file_gap_ascii_scope_dos() {
    assert_oracle_parity_expect(
        r#####"(progn
(defun df-gap-scope-case (file route coding inhibited)
  (with-temp-buffer
    (unless (eq route 'visit) (insert "old"))
    (let ((coding-system-for-read coding)
          (inhibit-eol-conversion inhibited)
          (disable-ascii-optimization nil)
          (enable-character-translation t)
          (standard-translation-table-for-decode nil)
          (set-auto-coding-function nil)
          (file-coding-system-alist nil))
      (insert-file-contents file (eq route 'visit) nil nil (eq route 'replace)))
    (list route inhibited (string-to-list (buffer-string)))))
(let ((file (make-temp-file "df-gap-scope-dos-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "a\r\nb\r\n" nil file nil 'silent))
        (list
         (df-gap-scope-case file 'replace 'utf-8-dos t)
         (df-gap-scope-case file 'ordinary 'utf-8-dos t)
         (df-gap-scope-case file 'visit 'utf-8-dos t)
         (df-gap-scope-case file 'replace 'utf-8-dos nil)
         (df-gap-scope-case file 'ordinary 'utf-8-dos nil)
         (df-gap-scope-case file 'visit 'utf-8-dos nil)))
    (delete-file file))))"#####,
        expect![[
            r#####""OK ((replace t (97 13 10 98 13 10)) (ordinary t (111 108 100 97 10 98 10)) (visit t (97 10 98 10)) (replace nil (97 10 98 10)) (ordinary nil (111 108 100 97 10 98 10)) (visit nil (97 10 98 10)))""#####
        ]],
    );
}

#[test]
fn file_gap_ascii_scope_mac() {
    assert_oracle_parity_expect(
        r#####"(progn
(defun df-gap-scope-case (file route coding inhibited)
  (with-temp-buffer
    (unless (eq route 'visit) (insert "old"))
    (let ((coding-system-for-read coding)
          (inhibit-eol-conversion inhibited)
          (disable-ascii-optimization nil)
          (enable-character-translation t)
          (standard-translation-table-for-decode nil)
          (set-auto-coding-function nil)
          (file-coding-system-alist nil))
      (insert-file-contents file (eq route 'visit) nil nil (eq route 'replace)))
    (list route inhibited (string-to-list (buffer-string)))))
(let ((file (make-temp-file "df-gap-scope-mac-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "a\rb\r" nil file nil 'silent))
        (list
         (df-gap-scope-case file 'replace 'utf-8-mac t)
         (df-gap-scope-case file 'ordinary 'utf-8-mac t)
         (df-gap-scope-case file 'visit 'utf-8-mac t)
         (df-gap-scope-case file 'replace 'utf-8-mac nil)
         (df-gap-scope-case file 'ordinary 'utf-8-mac nil)
         (df-gap-scope-case file 'visit 'utf-8-mac nil)))
    (delete-file file))))"#####,
        expect![[
            r#####""OK ((replace t (97 13 98 13)) (ordinary t (111 108 100 97 10 98 10)) (visit t (97 10 98 10)) (replace nil (97 10 98 10)) (ordinary nil (111 108 100 97 10 98 10)) (visit nil (97 10 98 10)))""#####
        ]],
    );
}
