//! Failed implicit REPLACE must finish its coding unwind before reporting errno.
//! GNU31.1/a360712c9d: fileio.c decide_coding_unwind, notfound and format pipeline.
//! Both forms were run on the attested linux-gtk3 oracle. EACCES requires an
//! unprivileged Unix filesystem runner; it signals permission-denied/modtime0.
//! Each row covers plain, auto-coding-enabled, change-hooks-enabled, both,
//! and a unibyte buffer (`raw_text_coding_system`), pinning start/end/after
//! markers and mark across `decide_coding_unwind`. A third row covers a
//! mutating `file-coding-system-alist` callback inserting raw bytes during
//! the probe.
//!
//! Note on the intermediate `find-operation-coding-system` probe:
//! GNU `fileio.c:5025` asserts `eassert (Z == BEG)` before `fileio.c:5044`
//! runs `bset_enable_multibyte_characters (current_buffer, Qnil)` without
//! adjusting `Z`/`ZV`. In a non-checking GNU 31.1 build, reaching `notfound:`
//! with a non-empty multibyte buffer leaves `Z != Z_BYTE` while unibyte, so
//! `Fbuffer_string` (`editfns.c:1707`) and `Fbuffer_substring` (`editfns.c:1561-1567`,
//! via `marker.c:167-184`) both enter `make_buffer_string_both` (`editfns.c:1611-1614`)
//! and copy `end_byte - start_byte` bytes into a `make_uninit_string (end - start)`
//! allocation — a GNU memory-safety bug (heap buffer overflow). This row
//! therefore cannot call `buffer-string` or `buffer-substring` inside
//! `sr21337-find`; it captures defined, memory-safe observables (`char-after`,
//! `get-byte`, `point`, `point-min`, `point-max`, `position-bytes`,
//! `buffer-size`, `enable-multibyte-characters`, undo/modified/saved-size/file)
//! there, and keeps full `buffer-string` snapshots for every post-unwind event.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

const PROBE_TEMPLATE: &str = r########"(progn
@@PRINT@@(require 'cl-lib)
(defvar sr21337-events nil)
(defvar sr21337-real-coding nil)
(defvar sr21337-file nil)
(defvar sr21337-truename nil)
(defvar sr21337-fallback nil)
(defvar sr21337-auto-answer nil)
(defvar sr21337-origin nil)
(defvar sr21337-throw nil)
(defvar sr21337-force-positive nil)
(defvar sr21337-permission nil)
(defvar sr21337-m-start nil)
(defvar sr21337-m-end nil)
(defvar sr21337-m-end-after nil)
(defun sr21337-markers ()
 (list (marker-position sr21337-m-start)
       (marker-position sr21337-m-end)
       (marker-position sr21337-m-end-after)
       (mark t)))
(defun sr21337-undo-shape ()
 (cond ((eq buffer-undo-list t) 'disabled)
       ((null buffer-undo-list) 'empty)
       (t (mapcar (lambda (entry)
                    (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry))
                  buffer-undo-list))))
(defun sr21337-snapshot ()
 (list (buffer-string) (point) (point-min) (point-max)
       enable-multibyte-characters (eq buffer-undo-list t)
       (buffer-modified-p) buffer-saved-size
       (equal buffer-file-name sr21337-file)
       (sr21337-markers)))
(defun sr21337-find-snapshot ()
 (list (char-after 1) (get-byte 1) (point) (point-min) (point-max)
       (position-bytes (point-max)) (buffer-size)
       enable-multibyte-characters (eq buffer-undo-list t)
       (buffer-modified-p) buffer-saved-size
       (equal buffer-file-name sr21337-file)
       (sr21337-markers)))
(defun sr21337-find (args)
 (push (list 'find (car args) (equal (nth 1 args) sr21337-file)
             (nth 2 args) (nth 5 args) (length args) (sr21337-find-snapshot))
       sr21337-events)
 (cons sr21337-fallback sr21337-fallback))
(defun sr21337-auto (filename n)
 (push (list 'auto n (equal filename sr21337-file)
             (multibyte-string-p filename)
             (string-to-list (file-name-nondirectory filename))
             (eq (current-buffer) sr21337-origin) (sr21337-snapshot)) sr21337-events)
 sr21337-auto-answer)
(defun sr21337-before (beg end)
 (push (list 'before beg end (sr21337-snapshot)) sr21337-events))
(defun sr21337-change-after (beg end old)
 (push (list 'change-after beg end old (sr21337-snapshot)) sr21337-events))
(defun sr21337-post (n)
 (push (list 'post-enter n (sr21337-snapshot)) sr21337-events)
 (save-excursion (goto-char (point-max)) (insert "X"))
 (push (list 'post-exit (sr21337-snapshot)) sr21337-events)
 n)
(define-coding-system 'sr21337-raw-post "Controlled failed-visit raw post-read callback"
 :coding-type 'raw-text :mnemonic ?S :eol-type 'unix
 :post-read-conversion #'sr21337-post)
(defun sr21337-coding (n visit)
 (push (list 'coding-enter n visit buffer-file-coding-system
             buffer-file-coding-system-explicit last-coding-system-used
             (sr21337-snapshot)) sr21337-events)
 (let ((value (funcall sr21337-real-coding n visit)))
  (push (list 'coding-exit buffer-file-coding-system
              buffer-file-coding-system-explicit (sr21337-snapshot)) sr21337-events)
  (when sr21337-throw (error "sr21337-after-coding"))
  (if sr21337-force-positive
      (progn (save-excursion (goto-char (point-max)) (insert "X")) 1)
    value)))
(defun sr21337-format (format n visit)
 (push (list 'format format n visit inhibit-modification-hooks (sr21337-snapshot))
       sr21337-events)
 n)
(defun sr21337-after-insert (n)
 (push (list 'after-insert n inhibit-modification-hooks (sr21337-snapshot))
       sr21337-events)
 n)
(defun sr21337-file-handler (operation &rest args)
 (if (eq operation 'unlock-file)
     (progn
      (push (list 'unlock
                  (cond ((equal (car args) sr21337-truename) 'truename)
                        ((equal (car args) sr21337-file) 'input) (t 'other))
                  (multibyte-string-p (car args))
                  (eq (current-buffer) sr21337-origin)
                  (sr21337-snapshot)) sr21337-events)
      nil)
   (let ((inhibit-file-name-handlers
          (cons #'sr21337-file-handler
                (and (eq inhibit-file-name-operation operation)
                     inhibit-file-name-handlers)))
         (inhibit-file-name-operation operation))
    (apply operation args))))
(defun sr21337-error (err)
 (message "DF21337-RAW-ERROR:%S" err)
 (if (memq (car err) '(file-missing permission-denied file-error))
     (let ((expected (if sr21337-permission
                         (list 'permission-denied "Opening input file" "Permission denied" sr21337-file)
                       (list 'file-missing "Opening input file" "No such file or directory" sr21337-file))))
       (list 'file-error-data (car err) (nth 1 err) (nth 2 err)
             (equal (nth 3 err) sr21337-file) (length err) (equal err expected)))
   (list 'error err)))
(let* ((directory (make-temp-file
                   (expand-file-name "sr21337-" (or (getenv "DF21337_TEMP_ROOT") temporary-file-directory)) t))
       (file (expand-file-name @@BASENAME@@ directory))
       (truename (expand-file-name "old-truename" directory))
       (saved-coding (symbol-function 'after-insert-file-set-coding))
       (saved-format (symbol-function 'format-decode)))
 (unwind-protect
  (progn
   @@SETUP@@
   (setq sr21337-real-coding saved-coding)
   (fset 'after-insert-file-set-coding #'sr21337-coding)
   (fset 'format-decode #'sr21337-format)
   (mapcar
    (lambda (case)
     (with-temp-buffer
      (let ((sr21337-events nil)
            (sr21337-file file) (sr21337-truename truename)
            (sr21337-origin (current-buffer))
            (sr21337-fallback (nth 4 case))
            (sr21337-auto-answer (nth 9 case))
            (sr21337-throw (nth 7 case))
            (sr21337-force-positive (nth 8 case))
            (sr21337-permission @@PERMISSION@@)
            sr21337-m-start sr21337-m-end sr21337-m-end-after)
       (when (nth 2 case) (set-buffer-multibyte nil))
       (insert (nth 1 case))
       (goto-char (point-max))
       (setq sr21337-m-start (copy-marker 1)
             sr21337-m-end (copy-marker (point-max))
             sr21337-m-end-after (copy-marker (point-max) t))
       (set-mark (point-max))
       (buffer-enable-undo)
       (setq buffer-undo-list nil buffer-saved-size -77)
       (set-buffer-modified-p t)
       (when @@UNLOCK@@ (setq buffer-file-truename truename))
       (let* ((coding-system-for-read (nth 3 case))
              (set-auto-coding-function (and (nth 5 case) #'sr21337-auto))
              (file-coding-system-alist '((".*" . sr21337-find)))
              (file-name-coding-system 'utf-8-unix)
              (default-file-name-coding-system 'utf-8-unix)
              (before-change-functions (and (nth 6 case) (list #'sr21337-before)))
              (after-change-functions (and (nth 6 case) (list #'sr21337-change-after)))
              (after-insert-file-functions (list #'sr21337-after-insert))
              (last-coding-system-used 'sentinel)
              (file-name-handler-alist
               (if @@UNLOCK@@
                   (cons (cons (regexp-quote directory) #'sr21337-file-handler) file-name-handler-alist)
                 file-name-handler-alist))
              (outcome (condition-case err
                           (list 'count (nth 1 (insert-file-contents file t nil nil @@REPLACE@@)))
                         (error (sr21337-error err)))))
         (list (car case) outcome (sr21337-snapshot)
               buffer-file-coding-system buffer-file-coding-system-explicit
               last-coding-system-used (visited-file-modtime)
               (recent-auto-save-p) (sr21337-undo-shape)
               (nreverse sr21337-events))))))
    @@CASES@@))
  (fset 'after-insert-file-set-coding saved-coding)
  (fset 'format-decode saved-format)
  (when (file-exists-p file) (ignore-errors (set-file-modes file 384)))
  (delete-directory directory t))))
"########;

const CASES: &str = r########"(list (list 'plain (string 233) nil nil 'iso-latin-1-unix nil nil nil nil 'utf-8-unix) (list 'auto (string 233) nil nil 'iso-latin-1-unix t nil nil nil 'utf-8-unix) (list 'hooks (string 233) nil nil 'iso-latin-1-unix nil t nil nil 'utf-8-unix) (list 'both (string 233) nil nil 'iso-latin-1-unix t t nil nil 'utf-8-unix) (list 'unibyte (unibyte-string 195 169) t nil 'iso-latin-1-unix nil nil nil nil 'utf-8-unix))"########;

enum OpenFailure {
    Missing,
    PermissionDenied,
}

fn failed_replace_form(failure: OpenFailure) -> String {
    let (basename, setup, permission) = match failure {
        OpenFailure::Missing => (r########""missing""########, r########"nil"########, "nil"),
        OpenFailure::PermissionDenied => (
            r########""unreadable""########,
            r########"(let ((coding-system-for-write 'no-conversion)) (write-region "hello\n" nil file nil 'silent)) (set-file-times file '(1 2 3 4000)) (set-file-modes file 0)"########,
            "t",
        ),
    };
    let mut form = PROBE_TEMPLATE.to_owned();
    for (token, fragment) in [
        ("@@PRINT@@", "(setq print-escape-nonascii t)\n"),
        ("@@BASENAME@@", basename),
        ("@@SETUP@@", setup),
        ("@@PERMISSION@@", permission),
        ("@@REPLACE@@", "t"),
        ("@@UNLOCK@@", "nil"),
        ("@@CASES@@", CASES),
    ] {
        form = form.replace(token, fragment);
    }
    form
}

#[test]
fn missing_replace_multibyte_positive_pipeline() {
    assert_oracle_parity_expect(
        &failed_replace_form(OpenFailure::Missing),
        expect![[
            r########""OK ((plain (file-error-data file-missing \"Opening input file\" \"No such file or directory\" t 4 t) (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1)) iso-latin-1-unix nil iso-latin-1-unix -1 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 2 1 2 3 1 nil t t -77 nil (1 2 2 2))) (coding-enter 2 t utf-8-unix nil iso-latin-1-unix (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (coding-exit iso-latin-1-unix nil (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (format nil 2 t t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))) (after-insert 2 t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))))) (auto (file-error-data file-missing \"Opening input file\" \"No such file or directory\" t 4 t) (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1)) iso-latin-1-unix nil iso-latin-1-unix -1 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 2 1 2 3 1 nil t t -77 nil (1 2 2 2))) (coding-enter 2 t utf-8-unix nil iso-latin-1-unix (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (coding-exit iso-latin-1-unix nil (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (format nil 2 t t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))) (after-insert 2 t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))))) (hooks (file-error-data file-missing \"Opening input file\" \"No such file or directory\" t 4 t) (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1)) iso-latin-1-unix nil iso-latin-1-unix -1 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 2 1 2 3 1 nil t t -77 nil (1 2 2 2))) (coding-enter 2 t utf-8-unix nil iso-latin-1-unix (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (coding-exit iso-latin-1-unix nil (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (format nil 2 t t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))) (after-insert 2 t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))))) (both (file-error-data file-missing \"Opening input file\" \"No such file or directory\" t 4 t) (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1)) iso-latin-1-unix nil iso-latin-1-unix -1 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 2 1 2 3 1 nil t t -77 nil (1 2 2 2))) (coding-enter 2 t utf-8-unix nil iso-latin-1-unix (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (coding-exit iso-latin-1-unix nil (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (format nil 2 t t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))) (after-insert 2 t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))))) (unibyte (file-error-data file-missing \"Opening input file\" \"No such file or directory\" t 4 t) (\"\\303\\251\" 1 1 3 nil nil nil 2 t (1 1 3 1)) raw-text-unix nil raw-text-unix -1 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 3 1 3 3 2 nil t t -77 nil (1 3 3 3))) (coding-enter 2 t utf-8-unix nil raw-text-unix (\"\\303\\251\" 1 1 3 nil nil nil 2 t (1 1 3 1))) (coding-exit raw-text-unix nil (\"\\303\\251\" 1 1 3 nil nil nil 2 t (1 1 3 1))) (format nil 2 t t (\"\\303\\251\" 1 1 3 nil t nil 2 t (1 1 3 1))) (after-insert 2 t (\"\\303\\251\" 1 1 3 nil t nil 2 t (1 1 3 1))))))""########
        ]],
    );
}

#[cfg(unix)]
#[test]
fn permission_denied_replace_implicit_pipeline() {
    assert_oracle_parity_expect(
        &failed_replace_form(OpenFailure::PermissionDenied),
        expect![[
            r########""OK ((plain (file-error-data permission-denied \"Opening input file\" \"Permission denied\" t 4 t) (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1)) iso-latin-1-unix nil iso-latin-1-unix 0 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 2 1 2 3 1 nil t t -77 nil (1 2 2 2))) (coding-enter 2 t utf-8-unix nil iso-latin-1-unix (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (coding-exit iso-latin-1-unix nil (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (format nil 2 t t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))) (after-insert 2 t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))))) (auto (file-error-data permission-denied \"Opening input file\" \"Permission denied\" t 4 t) (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1)) iso-latin-1-unix nil iso-latin-1-unix 0 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 2 1 2 3 1 nil t t -77 nil (1 2 2 2))) (coding-enter 2 t utf-8-unix nil iso-latin-1-unix (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (coding-exit iso-latin-1-unix nil (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (format nil 2 t t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))) (after-insert 2 t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))))) (hooks (file-error-data permission-denied \"Opening input file\" \"Permission denied\" t 4 t) (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1)) iso-latin-1-unix nil iso-latin-1-unix 0 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 2 1 2 3 1 nil t t -77 nil (1 2 2 2))) (coding-enter 2 t utf-8-unix nil iso-latin-1-unix (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (coding-exit iso-latin-1-unix nil (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (format nil 2 t t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))) (after-insert 2 t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))))) (both (file-error-data permission-denied \"Opening input file\" \"Permission denied\" t 4 t) (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1)) iso-latin-1-unix nil iso-latin-1-unix 0 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 2 1 2 3 1 nil t t -77 nil (1 2 2 2))) (coding-enter 2 t utf-8-unix nil iso-latin-1-unix (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (coding-exit iso-latin-1-unix nil (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t nil nil 2 t (1 1 3 1))) (format nil 2 t t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))) (after-insert 2 t (#(\"Ã©\" 0 2 (charset iso-8859-1)) 1 1 3 t t nil 2 t (1 1 3 1))))) (unibyte (file-error-data permission-denied \"Opening input file\" \"Permission denied\" t 4 t) (\"\\303\\251\" 1 1 3 nil nil nil 2 t (1 1 3 1)) raw-text-unix nil raw-text-unix 0 nil ((1 . 3)) ((find insert-file-contents t t nil 6 (195 195 3 1 3 3 2 nil t t -77 nil (1 3 3 3))) (coding-enter 2 t utf-8-unix nil raw-text-unix (\"\\303\\251\" 1 1 3 nil nil nil 2 t (1 1 3 1))) (coding-exit raw-text-unix nil (\"\\303\\251\" 1 1 3 nil nil nil 2 t (1 1 3 1))) (format nil 2 t t (\"\\303\\251\" 1 1 3 nil t nil 2 t (1 1 3 1))) (after-insert 2 t (\"\\303\\251\" 1 1 3 nil t nil 2 t (1 1 3 1))))))""########
        ]],
    );
}

#[test]
fn missing_replace_multibyte_probe_insertion() {
    // M1: a mutating `file-coding-system-alist` callback running `(insert "\303\251")`
    // during the raw unibyte probe must use GNU's unibyte byte/char accounting
    // (`insert_1_both` adds 2 chars / 2 bytes) in both dev and release builds,
    // then `decide_coding_unwind` re-decodes all 4 bytes to `"éé"`.
    assert_oracle_parity_expect(
        r########"(progn
(setq print-escape-nonascii t)
(defvar m1-ev nil)
(defvar m1-mstart nil)
(defvar m1-mend nil)
(defvar m1-menda nil)
(defun m1-markers ()
  (list (marker-position m1-mstart)
        (marker-position m1-mend)
        (marker-position m1-menda)
        (mark t)))
(defun m1-find (_args)
  (insert "\303\251")
  (push (list (point) (point-max) (buffer-size)
              (position-bytes (point-max))
              enable-multibyte-characters (m1-markers))
        m1-ev)
  nil)
(let* ((d (make-temp-file "m1-oracle-" t))
       (f (expand-file-name "missing" d)))
  (unwind-protect
      (with-temp-buffer
        (let ((m1-ev nil) m1-mstart m1-mend m1-menda)
          (insert (string 233))
          (goto-char 2)
          (setq m1-mstart (copy-marker 1)
                m1-mend (copy-marker 2)
                m1-menda (copy-marker 2 t))
          (set-mark 2)
          (let* ((coding-system-for-read nil)
                 (file-coding-system-alist '((".*" . m1-find)))
                 (err (condition-case e
                          (insert-file-contents f t nil nil t)
                        (error (car e)))))
            (list err (buffer-string) (buffer-size)
                  (point) (point-max) (m1-markers) (nreverse m1-ev)))))
    (delete-directory d t))))"########,
        expect![[
            r########""OK (file-missing \"éé\" 2 1 3 (1 1 3 1) ((4 4 3 5 nil (1 2 4 2))))""########
        ]],
    );
}
