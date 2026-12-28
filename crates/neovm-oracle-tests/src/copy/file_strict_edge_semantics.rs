//! Oracle parity tests for GNU `copy-file` semantics.
//!
//! GNU implements `copy-file` in `src/fileio.c`.  These tests cover observable
//! overwrite policy, directory-target expansion, regular-file requirements,
//! keep-time behavior, and public arity/type errors.

#[test]
fn oracle_copy_file_edges() {
    let form = r#"
(let* ((dir (make-temp-file "neomacs-oracle-copy-file-" t))
       (src (expand-file-name "src.txt" dir))
       (dst (expand-file-name "dst.txt" dir))
       (other (expand-file-name "other.txt" dir))
       (subdir (expand-file-name "sub" dir))
       (timecopy (expand-file-name "time.txt" dir)))
  (unwind-protect
      (progn
        (write-region "src" nil src nil 'silent)
        (write-region "old" nil dst nil 'silent)
        (make-directory subdir)
        (set-file-times src (seconds-to-time 1000))
        (read (string-replace dir "DIR" (prin1-to-string (list
         (condition-case err
             (copy-file src dst)
           (error (list (car err) (cdr err))))
         (copy-file src dst t)
         (with-temp-buffer
           (insert-file-contents dst)
           (buffer-string))
         (copy-file src (file-name-as-directory subdir) t)
         (with-temp-buffer
           (insert-file-contents (expand-file-name "src.txt" subdir))
           (buffer-string))
         (condition-case err
             (copy-file src subdir t)
           (error (list (car err) (cdr err))))
         (copy-file src timecopy t t)
         (equal (nth 5 (file-attributes src))
                (nth 5 (file-attributes timecopy)))
         (condition-case err
             (copy-file subdir other t)
           (error (list (car err) (cdr err))))
         (condition-case err
             (copy-file)
           (error (list (car err) (cdr err))))
         (condition-case err
             (copy-file 42 other)
           (error (list (car err) (cdr err)))))))))
    (delete-directory dir t)))"#;

    let expect = expect_test::expect![[
        r#""OK ((file-already-exists (\"File already exists\" \"DIR/dst.txt\")) nil \"src\" nil \"src\" (file-error (\"Opening output file\" \"Is a directory\" \"DIR/sub\")) nil t (file-error (\"Non-regular file\" \"Is a directory\" \"DIR/sub\")) (wrong-number-of-arguments (copy-file 0)) (wrong-type-argument (stringp 42)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
