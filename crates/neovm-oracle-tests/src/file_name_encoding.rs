//! Cross-platform `file-name-coding-system` parity tests for `load`, `require`,
//! `autoload-do-load`, `call-process`, and `call-process-region`.

#[cfg(unix)]
use super::common::assert_oracle_parity_expect;
#[cfg(unix)]
use expect_test::expect;

/// `load`, `require`, and `autoload-do-load` all funnel through GNU `openp`,
/// which runs `ENCODE_FILE` on every candidate path before touching the
/// filesystem while preserving the unencoded Lisp path for `load-file-name`.
///
/// Using a custom UTF-8 `:pre-write-conversion` coding system that rewrites
/// accented letters into ASCII suffixes and invokes `(garbage-collect)` works
/// on both Linux and macOS APFS while also exercising GC safety across
/// filename encoding.
#[cfg(unix)]
#[test]
fn oracle_load_require_autoload_honor_custom_file_name_coding_system() {
    assert_oracle_parity_expect(
        r#"(progn
             (defun fne-rewrite-pre-write (from _to)
               (save-excursion
                 (goto-char from)
                 (while (search-forward "\u00e9" nil t)
                   (replace-match "e_enc" t t))
                 (goto-char from)
                 (while (search-forward "\u00ef" nil t)
                   (replace-match "i_enc" t t)))
               (garbage-collect)
               nil)
             (define-coding-system 'fne-rewrite-utf-8
               "UTF-8 with custom filename rewrite and GC"
               :coding-type 'utf-8
               :mnemonic ?R
               :pre-write-conversion 'fne-rewrite-pre-write)
             (let* ((base (file-truename (make-temp-file "fne-rw-" t)))
                    (load-path (cons base load-path))
                    (feat (intern "na\u00efve")))
               (unwind-protect
                   (let ((file-name-coding-system 'fne-rewrite-utf-8))
                     (write-region
                      ";;; -*- lexical-binding: t; -*-\n(setq fne-rw-val 42 fne-rw-name load-file-name)\n"
                      nil (expand-file-name "caf\u00e9.el" base) nil 0)
                     (write-region
                      ";;; -*- lexical-binding: t; -*-\n(setq fne-rw-req load-file-name) (provide (intern \"na\\u00efve\"))\n"
                      nil (expand-file-name "na\u00efve.el" base) nil 0)
                     (write-region
                      ";;; -*- lexical-binding: t; -*-\n(setq fne-rw-auto load-file-name) (defun fne-rw-fn () 'auto-ok)\n"
                      nil (expand-file-name "r\u00e9sum\u00e9.el" base) nil 0)
                     (let ((disk (let ((file-name-coding-system 'binary))
                                   (sort (directory-files base nil "\\.el\\'") #'string<))))
                       (load "caf\u00e9" nil t)
                       (let* ((req (require feat))
                              (_ (autoload 'fne-rw-fn "r\u00e9sum\u00e9"))
                              (auto-res (fne-rw-fn)))
                         (list disk
                               fne-rw-val
                               (equal fne-rw-name (expand-file-name "caf\u00e9.el" base))
                               (eq req feat)
                               (featurep feat)
                               (equal fne-rw-req (expand-file-name "na\u00efve.el" base))
                               auto-res
                               (equal fne-rw-auto (expand-file-name "r\u00e9sum\u00e9.el" base))))))
                 (delete-directory base t))))"#,
        expect![[
            r#""OK ((\"cafe_enc.el\" \"nai_encve.el\" \"re_encsume_enc.el\") 42 t t t t auto-ok t)""#
        ]],
    );
}

/// On Linux filesystems that accept arbitrary non-UTF-8 byte sequences,
/// `load`, `require`, and `autoload-do-load` resolve files stored under
/// `iso-8859-1` `file-name-coding-system` while keeping `load-file-name`
/// multibyte.
#[cfg(target_os = "linux")]
#[test]
fn oracle_load_require_autoload_encode_file_names_iso_8859_1() {
    assert_oracle_parity_expect(
        r#"(let* ((base (file-truename (make-temp-file "fne-iso-" t)))
                  (load-path (cons base load-path))
                  (feat (intern "na\u00efve")))
             (unwind-protect
                 (let ((file-name-coding-system 'iso-8859-1))
                   (write-region
                    ";;; -*- lexical-binding: t; -*-\n(setq fne-iso-val 42 fne-iso-name load-file-name)\n"
                    nil (expand-file-name "caf\u00e9.el" base) nil 0)
                   (write-region
                    ";;; -*- lexical-binding: t; -*-\n(setq fne-iso-req load-file-name) (provide (intern \"na\\u00efve\"))\n"
                    nil (expand-file-name "na\u00efve.el" base) nil 0)
                   (write-region
                    ";;; -*- lexical-binding: t; -*-\n(setq fne-iso-auto load-file-name) (defun fne-iso-fn () 'auto-ok)\n"
                    nil (expand-file-name "r\u00e9sum\u00e9.el" base) nil 0)
                   (let ((disk (let ((file-name-coding-system 'binary))
                                 (sort (directory-files base nil "\\.el\\'") #'string<))))
                     (load "caf\u00e9" nil t)
                     (let* ((req (require feat))
                            (_ (autoload 'fne-iso-fn "r\u00e9sum\u00e9"))
                            (auto-res (fne-iso-fn)))
                       (list (mapcar (lambda (s) (list (multibyte-string-p s) (string-bytes s))) disk)
                             fne-iso-val
                             (equal fne-iso-name (expand-file-name "caf\u00e9.el" base))
                             (multibyte-string-p fne-iso-name)
                             (eq req feat)
                             (featurep feat)
                             (equal fne-iso-req (expand-file-name "na\u00efve.el" base))
                             auto-res
                             (equal fne-iso-auto (expand-file-name "r\u00e9sum\u00e9.el" base))))))
               (delete-directory base t)))"#,
        expect![[r#""OK (((nil 7) (nil 8) (nil 9)) 42 t t t t t auto-ok t)""#]],
    );
}

/// `call-process` and `call-process-region` must keep expanded destination
/// `LispString` text-property payloads GC-rooted across `ENCODE_FILE` when a
/// custom coding system's `:pre-write-conversion` triggers `(garbage-collect)`.
#[cfg(unix)]
#[test]
fn oracle_call_process_propertized_destinations_survive_gc_during_encoding() {
    assert_oracle_parity_expect(
        r#"(progn
             (defvar fne-gc-runs 0)
             (defun fne-gc-pre-write (_from _to)
               (setq fne-gc-runs (1+ fne-gc-runs))
               (garbage-collect)
               nil)
             (define-coding-system 'fne-gc-utf-8
               "UTF-8 with GC during pre-write conversion"
               :coding-type 'utf-8
               :mnemonic ?G
               :pre-write-conversion 'fne-gc-pre-write)
             (let* ((base (file-truename (make-temp-file "fne-callproc-" t)))
                    (default-directory (file-name-as-directory base))
                    (file-name-coding-system 'fne-gc-utf-8)
                    (file-name-handler-alist
                     (cons (cons "\\`fake:"
                                 (lambda (op &rest args)
                                   (if (eq op 'expand-file-name)
                                       (let ((leaf (substring (car args) 5)))
                                         (propertize (expand-file-name leaf base)
                                                     'tag (list 'fresh leaf (length leaf))))
                                     (let ((file-name-handler-alist nil))
                                       (apply op args)))))
                           file-name-handler-alist)))
               (unwind-protect
                   (let* ((rc (call-process "sh" nil
                                            (list (list :file "fake:caf\u00e9-out") "fake:caf\u00e9-err")
                                            nil "-c" "printf out; printf err >&2"))
                          (missing-err
                           (condition-case e
                               (call-process "sh" nil
                                             (list (list :file "fake:missing-dir/out") "fake:caf\u00e9-err2")
                                             nil "-c" "true")
                             (file-error (list (car e) (get-text-property 0 'tag (car (last e)))))))
                          (reg-rc (with-temp-buffer
                                    (insert "hello-region")
                                    (call-process-region (point-min) (point-max) "cat" nil
                                                         (list (list :file "fake:na\u00efve-reg") nil) nil))))
                     (list (> fne-gc-runs 0)
                           rc
                           (with-temp-buffer
                             (insert-file-contents (expand-file-name "caf\u00e9-out" base))
                             (buffer-string))
                           (with-temp-buffer
                             (insert-file-contents (expand-file-name "caf\u00e9-err" base))
                             (buffer-string))
                           missing-err
                           reg-rc
                           (with-temp-buffer
                             (insert-file-contents (expand-file-name "na\u00efve-reg" base))
                             (buffer-string))))
                 (delete-directory base t))))"#,
        expect![[
            r#""OK (t 0 \"out\" \"err\" (file-missing (fresh \"missing-dir/out\" 15)) 0 \"hello-region\")""#
        ]],
    );
}
