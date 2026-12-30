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

/// GNU `Fmake_temp_file_internal` (`src/fileio.c:795-805`) runs `DECODE_FILE`
/// before writing `TEXT`, closing the file descriptor via `close_file_unwind`
/// without unlinking the file. When `:post-read-conversion` throws, the
/// newly created file remains on disk and empty (0 bytes).
#[cfg(unix)]
#[test]
fn oracle_make_temp_file_internal_decodes_before_writing_text() {
    assert_oracle_parity_expect(
        r#"(progn
             (defun fne-throw-decode (_len) (throw 'fne-bail 'decoded-threw))
             (define-coding-system 'fne-throw-decode-utf-8
               "Throw on decode"
               :coding-type 'utf-8
               :mnemonic ?T
               :post-read-conversion 'fne-throw-decode)
             (let* ((dir (file-truename (make-temp-file "fne-tmp-" t)))
                    (prefix (expand-file-name "caf\u00e9-" dir)))
               (unwind-protect
                   (let* ((caught (catch 'fne-bail
                                    (let ((file-name-coding-system 'fne-throw-decode-utf-8))
                                      (make-temp-file-internal prefix nil ".tmp" "should-not-be-written"))))
                          (files (directory-files dir nil "^caf"))
                          (sizes (mapcar (lambda (f)
                                           (file-attribute-size
                                            (file-attributes (expand-file-name f dir))))
                                         files)))
                     (list caught (length files) sizes))
                 (delete-directory dir t))))"#,
        expect![[r#""OK (decoded-threw 1 (0))""#]],
    );
}

/// `require` preserves caller match data across `file-name-coding-system`
/// `:pre-write-conversion` hooks (on both successful loads and `noerror`
/// misses), and `load` safely concatenates raw unibyte `load-suffixes` entries
/// onto multibyte file names without corrupting multibyte representation.
#[cfg(unix)]
#[test]
fn oracle_require_preserves_match_data_across_coding_hooks_and_raw_load_suffix() {
    assert_oracle_parity_expect(
        r#"(progn
             (defun fne-match-pre-write (_from _to)
               (string-match "xyz" "abcxyzdef")
               nil)
             (define-coding-system 'fne-match-utf-8
               "UTF-8 with string-match in pre-write-conversion"
               :coding-type 'utf-8
               :mnemonic ?M
               :pre-write-conversion 'fne-match-pre-write)
             (let* ((base (file-truename (make-temp-file "fne-md-" t)))
                    (load-path (cons base load-path))
                    (feat (intern "na\u00efve-md"))
                    (missing (intern "missing-na\u00efve-md")))
               (unwind-protect
                   (let ((file-name-coding-system 'fne-match-utf-8))
                     (write-region
                      ";;; -*- lexical-binding: t; -*-\n(provide (intern \"na\\u00efve-md\"))\n"
                      nil (expand-file-name "na\u00efve-md.el" base) nil 0)
                     (string-match "bar" "foobarbaz")
                     (let* ((before (match-data))
                            (req-ok (require feat))
                            (after-ok (match-data))
                            (req-miss (require missing nil t))
                            (after-miss (match-data))
                            (raw-suffix-res (let ((load-suffixes (list (unibyte-string 128)))
                                                  (load-file-rep-suffixes (list "")))
                                              (load "caf\u00e9" t t))))
                       (list (eq req-ok feat)
                             (equal before after-ok)
                             req-miss
                             (equal before after-miss)
                             raw-suffix-res)))
                 (delete-directory base t))))"#,
        expect![[r#""OK (t t nil t nil)""#]],
    );
}

/// `call-process` and `make-process` encode both system-absolute program paths
/// and `exec-path` search candidates through `file-name-coding-system`
/// (`ENCODE_FILE`), matching GNU `openp` (`src/lread.c`, `src/callproc.c`,
/// `src/process.c`).
#[cfg(unix)]
#[test]
fn oracle_call_process_and_make_process_encode_executable_paths() {
    assert_oracle_parity_expect(
        r##"(progn
             (defun fne-exec-pre-write (from _to)
               (save-excursion
                 (goto-char from)
                 (while (search-forward "\u00e9" nil t)
                   (replace-match "e_enc" t t)))
               (garbage-collect)
               nil)
             (define-coding-system 'fne-exec-utf-8
               "UTF-8 with custom filename rewrite and GC for executable lookup"
               :coding-type 'utf-8
               :mnemonic ?E
               :pre-write-conversion 'fne-exec-pre-write)
             (let* ((base (file-truename (make-temp-file "fne-exec-" t)))
                    (tool (expand-file-name "caf\u00e9-tool" base)))
               (unwind-protect
                   (let ((file-name-coding-system 'fne-exec-utf-8)
                         (exec-path (cons base exec-path)))
                     (write-region "#!/bin/sh\nprintf exec-ok\n" nil tool nil 0)
                     (set-file-modes tool #o755)
                     (let ((disk (let ((file-name-coding-system 'binary))
                                   (directory-files base nil "^cafe")))
                           (abs-out (with-temp-buffer
                                      (list (call-process tool nil t nil) (buffer-string))))
                           (path-out (with-temp-buffer
                                       (list (call-process "caf\u00e9-tool" nil t nil) (buffer-string))))
                           (async-out (let* ((buf (generate-new-buffer " *fne-async*"))
                                             (proc (make-process :name "fne-exec"
                                                                 :buffer buf
                                                                 :connection-type 'pipe
                                                                 :sentinel #'ignore
                                                                 :command (list "caf\u00e9-tool"))))
                                        (while (process-live-p proc)
                                          (accept-process-output proc 0.1))
                                        ;; The process can be gone before its output is read.
                                        (while (accept-process-output proc 0.1))
                                        (prog1 (with-current-buffer buf (buffer-string))
                                          (kill-buffer buf)))))
                       (list disk abs-out path-out async-out)))
                 (delete-directory base t))))"##,
        expect![[r#""OK ((\"cafe_enc-tool\") (0 \"exec-ok\") (0 \"exec-ok\") \"exec-ok\")""#]],
    );
}

/// On Linux filesystems supporting arbitrary non-UTF-8 byte names, both
/// `call-process` and `make-process` find and execute programs stored under
/// `iso-8859-1` `file-name-coding-system`.
#[cfg(target_os = "linux")]
#[test]
fn oracle_call_process_and_make_process_encode_executable_paths_iso_8859_1() {
    assert_oracle_parity_expect(
        r##"(let* ((base (file-truename (make-temp-file "fne-exec-iso-" t)))
                  (tool (expand-file-name "caf\u00e9-tool" base)))
             (unwind-protect
                 (let ((file-name-coding-system 'iso-8859-1)
                       (exec-path (cons base exec-path)))
                   (write-region "#!/bin/sh\nprintf iso-ok\n" nil tool nil 0)
                   (set-file-modes tool #o755)
                   (let ((disk (let ((file-name-coding-system 'binary))
                                 (directory-files base nil "^caf")))
                         (abs-out (with-temp-buffer
                                    (list (call-process tool nil t nil) (buffer-string))))
                         (path-out (with-temp-buffer
                                     (list (call-process "caf\u00e9-tool" nil t nil) (buffer-string))))
                         (async-out (let* ((buf (generate-new-buffer " *fne-iso-async*"))
                                           (proc (make-process :name "fne-iso"
                                                               :buffer buf
                                                               :connection-type 'pipe
                                                               :sentinel #'ignore
                                                               :command (list "caf\u00e9-tool"))))
                                      (while (process-live-p proc)
                                        (accept-process-output proc 0.1))
                                      ;; The process can be gone before its output is read.
                                      (while (accept-process-output proc 0.1))
                                      (prog1 (with-current-buffer buf (buffer-string))
                                        (kill-buffer buf)))))
                     (list (mapcar #'string-bytes disk) abs-out path-out async-out)))
               (delete-directory base t)))"##,
        expect![[r#""OK ((9) (0 \"iso-ok\") (0 \"iso-ok\") \"iso-ok\")""#]],
    );
}

/// GNU `Fdump_emacs_portable` (`src/pdumper.c:4118-4120`) expands FILENAME via
/// `Fexpand_file_name (filename, Qnil)` (honoring `file-name-handler-alist` and
/// rejecting embedded NULs) and then encodes it with `ENCODE_FILE`
/// (`file-name-coding-system`).
#[cfg(unix)]
#[test]
fn oracle_dump_emacs_portable_expands_and_encodes_filename() {
    assert_oracle_parity_expect(
        r#"(progn
             (defun fne-dump-throw (_from _to)
               (throw 'saw-encode (buffer-string)))
             (define-coding-system 'fne-dump-utf8
               "Throw on dump-emacs-portable ENCODE_FILE"
               :coding-type 'utf-8
               :mnemonic ?D
               :pre-write-conversion 'fne-dump-throw)
             (list
              (let ((file-name-handler-alist
                     (list (cons "\\`fake-dump:"
                                 (lambda (op &rest args)
                                   (if (eq op 'expand-file-name)
                                       (throw 'saw-expand (cons op args))
                                     (apply op args)))))))
                (catch 'saw-expand
                  (dump-emacs-portable "fake-dump:out.pdmp")))
              (condition-case err
                  (dump-emacs-portable (concat "/tmp/bad" (string 0) ".pdmp"))
                (error (car err)))
              (let ((file-name-coding-system 'fne-dump-utf8))
                (catch 'saw-encode
                  (dump-emacs-portable "/tmp/caf\u00e9-dump.pdmp")))))"#,
        expect![[
            r#""OK ((expand-file-name \"fake-dump:out.pdmp\" nil) wrong-type-argument \"/tmp/café-dump.pdmp\")""#
        ]],
    );
}
