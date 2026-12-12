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

#[test]
fn file_gap_ascii_scope_unix() {
    assert_oracle_parity_expect(
        r#####"(progn
(defun df-gap-unix-case (file route coding inhibited)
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
(let ((file (make-temp-file "df-gap-unix-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "a\nb\n" nil file nil 'silent))
        (list
         (df-gap-unix-case file 'replace 'utf-8-unix t)
         (df-gap-unix-case file 'ordinary 'utf-8-unix t)
         (df-gap-unix-case file 'visit 'utf-8-unix t)
         (df-gap-unix-case file 'replace 'utf-8-unix nil)
         (df-gap-unix-case file 'ordinary 'utf-8-unix nil)
         (df-gap-unix-case file 'visit 'utf-8-unix nil)
         (df-gap-unix-case file 'replace 'utf-8 t)
         (df-gap-unix-case file 'ordinary 'utf-8 t)
         (df-gap-unix-case file 'visit 'utf-8 t)
         (df-gap-unix-case file 'replace 'utf-8 nil)
         (df-gap-unix-case file 'ordinary 'utf-8 nil)
         (df-gap-unix-case file 'visit 'utf-8 nil)))
    (delete-file file))))"#####,
        expect![[
            r#####""OK ((replace t (97 10 98 10)) (ordinary t (111 108 100 97 10 98 10)) (visit t (97 10 98 10)) (replace nil (97 10 98 10)) (ordinary nil (111 108 100 97 10 98 10)) (visit nil (97 10 98 10)) (replace t (97 10 98 10)) (ordinary t (111 108 100 97 10 98 10)) (visit t (97 10 98 10)) (replace nil (97 10 98 10)) (ordinary nil (111 108 100 97 10 98 10)) (visit nil (97 10 98 10)))""#####
        ]],
    );
}

#[test]
fn file_gap_ascii_scope_undecided_crlf_inhibit() {
    assert_oracle_parity_expect(
        r#####"(progn
(defun df-gap-undecided-case (file route inhibited)
  (with-temp-buffer
    (unless (eq route 'visit) (insert "old"))
    (let ((coding-system-for-read 'utf-8)
          (inhibit-eol-conversion inhibited)
          (disable-ascii-optimization nil)
          (enable-character-translation t)
          (standard-translation-table-for-decode nil)
          (set-auto-coding-function nil)
          (file-coding-system-alist nil))
      (insert-file-contents file (eq route 'visit) nil nil (eq route 'replace)))
    (list route inhibited (string-to-list (buffer-string)))))
(let ((file (make-temp-file "df-gap-undecided-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "a\r\nb\r\n" nil file nil 'silent))
        (list
         (df-gap-undecided-case file 'replace t)
         (df-gap-undecided-case file 'ordinary t)
         (df-gap-undecided-case file 'visit t)
         (df-gap-undecided-case file 'replace nil)
         (df-gap-undecided-case file 'ordinary nil)
         (df-gap-undecided-case file 'visit nil)))
    (delete-file file))))"#####,
        expect![[
            r#####""OK ((replace t (97 13 10 98 13 10)) (ordinary t (111 108 100 97 13 10 98 13 10)) (visit t (97 13 10 98 13 10)) (replace nil (97 10 98 10)) (ordinary nil (111 108 100 97 10 98 10)) (visit nil (97 10 98 10)))""#####
        ]],
    );
}

#[test]
fn file_gap_ascii_scope_unibyte_destination() {
    assert_oracle_parity_expect(
        r#####"(progn
(defun df-gap-unibyte-case (file coding)
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert "old")
    (let ((coding-system-for-read coding)
          (inhibit-eol-conversion nil)
          (disable-ascii-optimization nil)
          (enable-character-translation t)
          (standard-translation-table-for-decode nil)
          (set-auto-coding-function nil)
          (file-coding-system-alist nil))
      (insert-file-contents file nil nil nil 'replace))
    (list coding (string-to-list (buffer-string)))))
(let ((file (make-temp-file "df-gap-unibyte-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "a\r\nb\r\n" nil file nil 'silent))
        (list
         (df-gap-unibyte-case file 'utf-8-dos)
         (df-gap-unibyte-case file 'utf-8-mac)
         (df-gap-unibyte-case file 'utf-8)))
    (delete-file file))))"#####,
        expect![[
            r#####""OK ((utf-8-dos (97 10 98 10)) (utf-8-mac (97 10 10 98 10 10)) (utf-8 (97 10 98 10)))""#####
        ]],
    );
}

#[test]
fn file_gap_ascii_scope_disable_ascii_optimization() {
    assert_oracle_parity_expect(
        r#####"(progn
(defun df-gap-disabled-case (file route)
  (with-temp-buffer
    (unless (eq route 'visit) (insert "old"))
    (let ((coding-system-for-read 'utf-8-dos)
          (inhibit-eol-conversion nil)
          (disable-ascii-optimization t)
          (enable-character-translation t)
          (standard-translation-table-for-decode nil)
          (set-auto-coding-function nil)
          (file-coding-system-alist nil))
      (insert-file-contents file (eq route 'visit) nil nil (eq route 'replace)))
    (list route (string-to-list (buffer-string)))))
(let ((file (make-temp-file "df-gap-disabled-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "a\r\nb\r\n" nil file nil 'silent))
        (list
         (df-gap-disabled-case file 'replace)
         (df-gap-disabled-case file 'ordinary)
         (df-gap-disabled-case file 'visit)))
    (delete-file file))))"#####,
        expect![[
            r#####""OK ((replace (97 10 98 10)) (ordinary (111 108 100 97 10 98 10)) (visit (97 10 98 10)))""#####
        ]],
    );
}
