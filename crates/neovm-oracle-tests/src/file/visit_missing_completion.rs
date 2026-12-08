//! VISIT completion, deferred file errors, and native metadata ownership.
//!
//! Expectations were measured independently on checked GNU Emacs 31.1,
//! source a360712c9d272d950d8d8255ef74570f7e90b7d9, through the standard
//! canonical oracle evaluation program. Each form is an independent probe.
//! oracle profile: linux-gtk3
//! oracle features: CAIRO DBUS FREETYPE GIF GLIB GMP GNUTLS GSETTINGS HARFBUZZ JPEG LCMS2 LIBXML2 MODULES NOTIFY INOTIFY PDUMPER PNG RSVG SECCOMP THREADS TIFF TOOLKIT_SCROLL_BARS TREE_SITTER WEBP X11 XDBE XIM XINERAMA XINPUT2 XPM XRANDR GTK3 ZLIB
//!
//! On the observed Neomacs 130d3623a72c baseline, five regression rows differ
//! from GNU and five ownership/error-path controls already agree. Per-row
//! comments distinguish those observations; controls are not claimed as RED.
//!
//! Run against a fresh candidate and the checked oracle:
//! `NEOVM_ORACLE_MODE=verify NEOVM_FORCE_ORACLE_PATH="$oracle"`
//! `NEOVM_BINARY_PATH="$candidate/runtime/neomacs"`
//! `NEOMACS_RUNTIME_ROOT="$candidate/runtime-root"`
//! `cargo nextest run --locked --cargo-profile release-fast -p neovm-oracle-tests`
//! `--lib -E 'test(file::visit_missing_completion::)' --no-tests fail`
//! `--retries 0 --no-fail-fast --test-threads 1`.
//! The command is required verification; this header does not claim a Rust run.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn missing_visit_completes_coding_before_file_missing() {
    // Observed RED on baseline130d; the checked GNU outcome is the expectation.
    assert_oracle_parity_expect(
        r########"(progn
(defvar mv-events nil)
(defvar mv-real-coding nil)
(defun mv-coding (n visit)
 (push (list 'coding-enter n visit buffer-file-coding-system
             buffer-file-coding-system-explicit last-coding-system-used)
       mv-events)
 (prog1 (funcall mv-real-coding n visit)
  (push (list 'coding-exit buffer-file-coding-system
              buffer-file-coding-system-explicit)
        mv-events)))
(defun mv-after (n) (push (list 'after n) mv-events) n)
(let* ((directory (make-temp-file "missing-visit-phase-" t))
       (file (expand-file-name "new-file" directory))
       (saved-coding (symbol-function 'after-insert-file-set-coding)))
 (unwind-protect
  (progn
   (setq mv-real-coding saved-coding)
   (fset 'after-insert-file-set-coding #'mv-coding)
   (with-temp-buffer
    (buffer-enable-undo)
    (setq buffer-undo-list nil buffer-saved-size -77)
    (set-buffer-modified-p t)
    (let* ((coding-system-for-read 'raw-text)
           (file-coding-system-alist nil)
           (last-coding-system-used 'sentinel)
           (mv-events nil)
           (after-insert-file-functions (list #'mv-after))
           (result (condition-case err
                       (list 'count (nth 1 (insert-file-contents file t)))
                     (error (list 'error (car err))))))
      (list result (equal buffer-file-name file)
            enable-multibyte-characters buffer-file-coding-system
            buffer-file-coding-system-explicit last-coding-system-used
            buffer-saved-size (recent-auto-save-p) (buffer-modified-p)
            (cond ((eq buffer-undo-list t) 'disabled)
                  ((null buffer-undo-list) 'empty) (t 'entries))
            (point) (buffer-string) (nreverse mv-events)))))
  (fset 'after-insert-file-set-coding saved-coding)
  (delete-directory directory))))"########,
        expect![[
            r########""OK ((error file-missing) t nil raw-text (raw-text) raw-text 0 nil nil empty 1 \"\" ((coding-enter 0 t raw-text nil raw-text) (coding-exit raw-text (raw-text))))""########
        ]],
    );
}

#[test]
fn replace_visit_completes_before_missing_file_error() {
    // Observed RED on baseline130d; the checked GNU outcome is the expectation.
    assert_oracle_parity_expect(
        r########"(progn
(defvar mv-r-events nil)
(defvar mv-r-file nil)
(defvar mv-r-real-coding nil)
(defun mv-r-coding (n visit)
 (push (list 'coding n visit (equal buffer-file-name mv-r-file)
             (buffer-modified-p) buffer-saved-size) mv-r-events)
 (funcall mv-r-real-coding n visit))
(defun mv-r-after (n)
 (push (list 'after n (equal buffer-file-name mv-r-file)
             (buffer-modified-p) buffer-saved-size) mv-r-events) n)
(let* ((directory (make-temp-file "replace-visit-phase-" t))
       (existing (expand-file-name "existing" directory))
       (missing (expand-file-name "missing" directory))
       (saved-coding (symbol-function 'after-insert-file-set-coding)))
 (unwind-protect
  (progn
   (let ((coding-system-for-write 'no-conversion))
    (write-region "new\n" nil existing nil 'silent))
   (setq mv-r-real-coding saved-coding)
   (fset 'after-insert-file-set-coding #'mv-r-coding)
   (mapcar
    (lambda (file)
     (with-temp-buffer
      (insert "old\n") (goto-char 2)
      (buffer-enable-undo)
      (setq buffer-undo-list nil buffer-saved-size -77)
      (set-buffer-modified-p t)
      (let* ((mv-r-events nil) (mv-r-file file)
             (coding-system-for-read 'utf-8-unix)
             (file-coding-system-alist nil) (set-auto-coding-function nil)
             (last-coding-system-used 'sentinel)
             (after-insert-file-functions (list #'mv-r-after))
             (result (condition-case err
                         (list 'count (nth 1 (insert-file-contents file t nil nil t)))
                       (error (list 'error (car err))))))
       (list (if (equal file existing) 'existing 'missing) result
             (equal buffer-file-name file) (point) (buffer-string)
             buffer-file-coding-system buffer-file-coding-system-explicit last-coding-system-used
             buffer-saved-size (buffer-modified-p)
             (cond ((eq buffer-undo-list t) 'disabled)
                   ((null buffer-undo-list) 'empty) (t 'entries))
             (nreverse mv-r-events)))))
    (list existing missing)))
  (fset 'after-insert-file-set-coding saved-coding)
  (delete-directory directory t))))"########,
        expect![[
            r########""OK ((existing (count 3) t 2 \"new\\n\" utf-8-unix (utf-8-unix) utf-8-unix 4 nil entries ((coding 3 t t nil 4) (after 4 t nil 4))) (missing (error file-missing) t 2 \"old\\n\" utf-8-unix (utf-8-unix) utf-8-unix 4 nil empty ((coding 0 t t nil 4))))""########
        ]],
    );
}

#[test]
fn missing_visit_validates_explicit_coding_before_bookkeeping() {
    // Observed RED on baseline130d; the checked GNU outcome is the expectation.
    assert_oracle_parity_expect(
        r########"(progn
(let* ((directory (make-temp-file "missing-visit-validation-" t))
       (file (expand-file-name "new-file" directory)))
 (unwind-protect
  (mapcar
   (lambda (coding)
    (with-temp-buffer
     (buffer-enable-undo)
     (setq buffer-undo-list nil buffer-saved-size -77)
     (set-buffer-modified-p t)
     (let* ((coding-system-for-read coding)
            (file-coding-system-alist nil)
            (last-coding-system-used 'sentinel)
            (result
             (condition-case err
                 (list 'count (nth 1 (insert-file-contents file t)))
               (error
                (list 'error (car err)
                      (when (memq (car err) '(coding-system-error wrong-type-argument))
                       (cdr err)))))))
      (list coding result (equal buffer-file-name file) (buffer-modified-p)
            buffer-file-coding-system buffer-file-coding-system-explicit
            last-coding-system-used buffer-saved-size
            enable-multibyte-characters
            (cond ((eq buffer-undo-list t) 'disabled)
                  ((null buffer-undo-list) 'empty) (t 'entries))
            (point) (buffer-string)))))
   '(mv-unknown-coding "utf-8" 17))
  (delete-directory directory))))"########,
        expect![[
            r########""OK ((mv-unknown-coding (error coding-system-error (mv-unknown-coding)) nil t utf-8-unix nil sentinel -77 t empty 1 \"\") (\"utf-8\" (error wrong-type-argument (symbolp \"utf-8\")) nil t utf-8-unix nil sentinel -77 t empty 1 \"\") (17 (error wrong-type-argument (symbolp 17)) nil t utf-8-unix nil sentinel -77 t empty 1 \"\"))""########
        ]],
    );
}

#[test]
fn visit_records_descriptor_mtime_before_post_read_touch() {
    // Already matches checked GNU on baseline130d; retain this behavior as a control.
    assert_oracle_parity_expect(
        r########"(progn
(defvar mv-touch-file nil)
(defvar mv-touch-events nil)
(defun mv-touch-before (beg end)
  (push (list 'before beg end (point)) mv-touch-events)
  (set-file-times mv-touch-file '(0 200 0 0)))
(defun mv-touch-post (n)
  (push (list 'post n (point)) mv-touch-events)
  (set-file-times mv-touch-file '(0 200 0 0)) n)
(define-coding-system 'mv-touch-utf8 "Touch source timestamp after native file read"
 :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
 :post-read-conversion #'mv-touch-post)
(let ((file (make-temp-file "visit-descriptor-time-")))
 (unwind-protect
  (progn
   (let ((coding-system-for-write 'no-conversion))
    (write-region "abc" nil file nil 'silent))
   (set-file-times file '(0 100 0 0))
   (let ((descriptor-time (file-attribute-modification-time (file-attributes file))))
    (with-temp-buffer
     (buffer-enable-undo)
     (setq buffer-undo-list nil buffer-saved-size -77)
     (set-buffer-modified-p t)
     (let* ((mv-touch-file file) (mv-touch-events nil)
            (coding-system-for-read 'mv-touch-utf8)
            (file-coding-system-alist nil) (set-auto-coding-function nil)
            (before-change-functions (list #'mv-touch-before))
            (result (condition-case err (list 'count (nth 1 (insert-file-contents file t)))
                      (error (list 'error (car err)))))
            (after-time (file-attribute-modification-time (file-attributes file))))
      (list result (nreverse mv-touch-events)
            (equal buffer-file-name file) (point) (buffer-string)
            (visited-file-modtime) descriptor-time after-time
            (equal (visited-file-modtime) descriptor-time)
            (equal (visited-file-modtime) after-time)
            buffer-saved-size (buffer-modified-p)
            (cond ((eq buffer-undo-list t) 'disabled)
                  ((null buffer-undo-list) 'empty) (t 'entries)))))))
  (delete-file file))))"########,
        expect![[
            r########""OK ((count 3) ((post 3 1)) t 1 \"abc\" (0 100 0 0) (0 100 0 0) (0 200 0 0) t nil 3 nil empty)""########
        ]],
    );
}

#[test]
fn handler_visit_keeps_handler_filename_and_mtime() {
    // Already matches checked GNU on baseline130d; retain this behavior as a control.
    assert_oracle_parity_expect(
        r########"(progn
(defvar mv-h-events nil)
(defvar mv-h-owned "/virtual/mv-handler-owned")
(defvar mv-h-real-coding nil)
(defun mv-h-handler (operation &rest args)
  (when (eq operation 'insert-file-contents)
    (push (list 'handler (nth 1 args) (nth 4 args)) mv-h-events)
    (insert "handler\n")
    (when (nth 1 args)
      (setq buffer-file-name mv-h-owned buffer-file-truename mv-h-owned)
      (set-visited-file-modtime '(0 300 0 0)))
    (setq buffer-saved-size 99 last-coding-system-used 'utf-8-unix)
    (set-buffer-modified-p t)
    (list (car args) 8)))
(put 'mv-h-handler 'operations '(insert-file-contents))
(defun mv-h-coding (n visit)
  (push (list 'coding n visit (equal buffer-file-name mv-h-owned)
              (visited-file-modtime) (buffer-modified-p) buffer-saved-size) mv-h-events)
  (funcall mv-h-real-coding n visit))
(defun mv-h-after (n)
  (push (list 'after n (equal buffer-file-name mv-h-owned)
              (visited-file-modtime) (buffer-modified-p) buffer-saved-size) mv-h-events) n)
(let* ((directory (make-temp-file "handler-visit-phase-" t))
       (file (expand-file-name "virtual" directory))
       (saved-coding (symbol-function 'after-insert-file-set-coding)))
  (unwind-protect
      (progn
        (setq mv-h-real-coding saved-coding)
        (fset 'after-insert-file-set-coding #'mv-h-coding)
        (with-temp-buffer
          (buffer-enable-undo)
          (setq buffer-undo-list nil buffer-saved-size -77)
          (let ((mv-h-events nil)
                (file-name-handler-alist (list (cons (regexp-quote file) #'mv-h-handler)))
                (coding-system-for-read 'utf-8-unix)
                (file-coding-system-alist nil) (set-auto-coding-function nil)
                (after-insert-file-functions (list #'mv-h-after))
                (result nil))
            (setq result
                  (condition-case err
                      (list 'count (nth 1 (insert-file-contents file t)))
                    (error (list 'error (car err)))))
            (list result (equal buffer-file-name mv-h-owned)
                  (equal buffer-file-truename mv-h-owned) (visited-file-modtime)
                  (point) (buffer-string) buffer-saved-size (buffer-modified-p)
                  (cond ((eq buffer-undo-list t) 'disabled)
                        ((null buffer-undo-list) 'empty) (t 'entries))
                  (nreverse mv-h-events)))))
    (fset 'after-insert-file-set-coding saved-coding)
    (delete-directory directory t))))"########,
        expect![[
            r########""OK ((count 8) t t (0 300 0 0) 9 \"handler\\n\" 8 nil empty ((handler t nil) (coding 0 t t (0 300 0 0) nil 8)))""########
        ]],
    );
}

#[test]
fn visit_restores_post_read_current_before_completion() {
    // Already matches checked GNU on baseline130d; retain this behavior as a control.
    assert_oracle_parity_expect(
        r########"(progn
(defvar mv-p-origin nil)
(defvar mv-p-other nil)
(defvar mv-p-file nil)
(defvar mv-p-events nil)
(defvar mv-p-real-coding nil)
(defun mv-p-label ()
 (cond ((eq (current-buffer) mv-p-origin) 'origin)
       ((eq (current-buffer) mv-p-other) 'other) (t 'unexpected)))
(defun mv-p-post (n)
 (push (list 'post n (mv-p-label) (point)) mv-p-events)
 (set-buffer mv-p-other)
 (push (list 'post-exit n (mv-p-label) (point)) mv-p-events) n)
(defun mv-p-coding (n visit)
 (push (list 'coding n visit (mv-p-label) (equal buffer-file-name mv-p-file)
             buffer-saved-size (buffer-modified-p)) mv-p-events)
 (funcall mv-p-real-coding n visit))
(defun mv-p-after (n)
 (push (list 'after n (mv-p-label) (equal buffer-file-name mv-p-file)
             buffer-saved-size (buffer-modified-p)) mv-p-events) n)
(defun mv-p-snapshot (buffer)
 (with-current-buffer buffer
  (list (equal buffer-file-name mv-p-file) (point) (buffer-string)
        buffer-saved-size (buffer-modified-p)
        (cond ((eq buffer-undo-list t) 'disabled)
              ((null buffer-undo-list) 'empty) (t 'entries)))))
(define-coding-system 'mv-p-utf8 "Switch current after file decoding"
 :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?P :eol-type 'unix
 :post-read-conversion #'mv-p-post)
(let ((file (make-temp-file "visit-post-current-"))
      (origin (generate-new-buffer " *mv-post-origin*"))
      (other (generate-new-buffer " *mv-post-other*"))
      (saved-coding (symbol-function 'after-insert-file-set-coding)))
 (unwind-protect
  (progn
   (let ((coding-system-for-write 'no-conversion))
    (write-region "abc" nil file nil 'silent))
   (setq mv-p-real-coding saved-coding)
   (fset 'after-insert-file-set-coding #'mv-p-coding)
   (with-current-buffer other
    (insert "XYZ") (goto-char 2)
    (buffer-enable-undo)
    (setq buffer-undo-list nil buffer-saved-size -88)
    (set-buffer-modified-p t))
   (set-buffer origin)
   (buffer-enable-undo)
   (setq buffer-undo-list nil buffer-saved-size -77)
   (set-buffer-modified-p t)
   (let* ((mv-p-origin origin) (mv-p-other other) (mv-p-file file) (mv-p-events nil)
          (coding-system-for-read 'mv-p-utf8)
          (file-coding-system-alist nil) (set-auto-coding-function nil)
          (after-insert-file-functions (list #'mv-p-after))
          (result (condition-case err (list 'count (nth 1 (insert-file-contents file t)))
                    (error (list 'error (car err))))))
    (list result (mv-p-label) (nreverse mv-p-events)
          (mv-p-snapshot origin) (mv-p-snapshot other))))
  (fset 'after-insert-file-set-coding saved-coding)
  (when (buffer-live-p origin) (kill-buffer origin))
  (when (buffer-live-p other) (kill-buffer other))
  (delete-file file))))"########,
        expect![[
            r########""OK ((count 3) origin ((post 3 origin 1) (post-exit 3 other 2) (coding 3 t origin t 3 nil) (after 3 origin t 3 nil)) (t 1 \"abc\" 3 nil empty) (nil 2 \"XYZ\" -88 t empty))""########
        ]],
    );
}

#[test]
fn empty_visit_and_missing_nonvisit_keep_their_error_paths() {
    // Already matches checked GNU on baseline130d; retain this behavior as a control.
    assert_oracle_parity_expect(
        r########"(progn
(let* ((directory (make-temp-file "visit-empty-controls-" t))
       (existing (expand-file-name "empty" directory))
       (missing (expand-file-name "missing" directory)))
 (unwind-protect
  (progn
   (let ((coding-system-for-write 'no-conversion))
    (write-region "" nil existing nil 'silent))
   (mapcar
    (lambda (case)
     (with-temp-buffer
      (buffer-enable-undo)
      (setq buffer-undo-list nil buffer-saved-size -77)
      (set-buffer-modified-p t)
      (let* ((file (car case)) (visit (cadr case))
             (coding-system-for-read 'raw-text)
             (file-coding-system-alist nil) (set-auto-coding-function nil)
             (last-coding-system-used 'sentinel)
             (result (condition-case err (list 'count (nth 1 (insert-file-contents file visit)))
                       (error (list 'error (car err))))))
       (list (if (equal file existing) 'existing-empty 'missing) visit result
             (equal buffer-file-name file) enable-multibyte-characters
             buffer-file-coding-system buffer-file-coding-system-explicit last-coding-system-used
             buffer-saved-size (buffer-modified-p)
             (cond ((eq buffer-undo-list t) 'disabled)
                   ((null buffer-undo-list) 'empty) (t 'entries))
             (point) (buffer-string)))))
    (list (list existing t) (list missing nil))))
  (delete-directory directory t))))"########,
        expect![[
            r########""OK ((existing-empty t (count 0) t nil raw-text-unix (raw-text) raw-text 0 nil empty 1 \"\") (missing nil (error file-missing) nil t utf-8-unix nil sentinel -77 t empty 1 \"\"))""########
        ]],
    );
}

#[test]
fn visit_second_unlock_receives_encoded_native_filename() {
    // Observed RED on baseline130d; the checked GNU outcome is the expectation.
    assert_oracle_parity_expect(
        r########"(progn
(defvar ev-unlock-events nil)
(defun ev-unlock-observer (operation &rest args)
  (if (eq operation 'unlock-file)
      (let* ((name (car args))
             (base (file-name-nondirectory name)))
        (push (list (if ev-unlock-events 'input 'old)
                    (multibyte-string-p name)
                    (string-to-list base) (string-bytes base))
              ev-unlock-events))
    (error "Observer reached an unexpected file operation"))
  nil)
;; The native read is not delegated to this observer.
(put 'ev-unlock-observer 'operations '(unlock-file))
(let* ((directory (make-temp-file "encoded-visit-unlock-" t))
       (unicode (decode-coding-string (unibyte-string 99 97 102 195 169)
                                     'utf-8-unix))
       (old-file (expand-file-name (concat unicode "-old") directory))
       (ascii-file (string-as-unibyte (expand-file-name "ascii-input" directory)))
       (unicode-file (expand-file-name (concat unicode "-input") directory))
       (file-name-coding-system 'utf-8-unix)
       (default-file-name-coding-system 'utf-8-unix)
       (create-lockfiles nil))
  (unwind-protect
      (progn
        (dolist (file (list old-file ascii-file unicode-file))
          (let ((coding-system-for-write 'no-conversion))
            (write-region "abc" nil file nil 'silent)))
        (mapcar
         (lambda (case)
           (let ((file (cadr case)))
             (with-temp-buffer
               (setq buffer-file-truename old-file)
               (let* ((ev-unlock-events nil)
                      (coding-system-for-read 'utf-8-unix)
                      (set-auto-coding-function nil)
                      (file-coding-system-alist nil)
                      (format-alist nil)
                      (after-insert-file-functions nil)
                      (file-name-handler-alist
                       (cons (cons (concat "\\`" (regexp-quote directory) "/.*\\'")
                                   #'ev-unlock-observer)
                             file-name-handler-alist))
                      (result (insert-file-contents file t)))
                 (list (car case) (multibyte-string-p file) (nth 1 result)
                       (nreverse ev-unlock-events)
                       (equal buffer-file-name file)
                       (multibyte-string-p buffer-file-name)
                       (buffer-modified-p) buffer-saved-size (buffer-string))))))
         (list (list 'ascii-control ascii-file)
               (list 'nonascii unicode-file))))
    (delete-file old-file)
    (delete-file ascii-file)
    (delete-file unicode-file)
    (delete-directory directory))))"########,
        expect![[
            r########""OK ((ascii-control nil 3 ((old t (99 97 102 233 45 111 108 100) 9) (input nil (97 115 99 105 105 45 105 110 112 117 116) 11)) t nil nil 3 \"abc\") (nonascii t 3 ((old t (99 97 102 233 45 111 108 100) 9) (input nil (99 97 102 195 169 45 105 110 112 117 116) 11)) t t nil 3 \"abc\"))""########
        ]],
    );
}

#[test]
fn visit_retains_preopen_filename_encoding_through_post_read() {
    // Observed RED on baseline130d; the checked GNU outcome is the expectation.
    assert_oracle_parity_expect(
        r########"(progn
(defvar ev-timing-events nil)
(defvar ev-timing-unlock-count 0)
(defun ev-timing-post (n)
  (push (list 'post-enter n file-name-coding-system) ev-timing-events)
  (setq file-name-coding-system 'iso-latin-1-unix)
  (push (list 'post-exit file-name-coding-system) ev-timing-events)
  n)
(define-coding-system 'ev-timing-utf8 "UTF-8 filename timing observer"
 :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?U
 :eol-type 'unix :post-read-conversion #'ev-timing-post)
(defun ev-timing-unlock (operation &rest args)
  (if (eq operation 'unlock-file)
      (let* ((name (car args))
             (base (file-name-nondirectory name)))
        (push (list 'unlock
                    (if (= ev-timing-unlock-count 0) 'old 'input)
                    file-name-coding-system
                    (multibyte-string-p name)
                    (string-to-list base) (string-bytes base))
              ev-timing-events)
        (setq ev-timing-unlock-count (1+ ev-timing-unlock-count)))
    (error "Observer reached an unexpected file operation"))
  nil)
(put 'ev-timing-unlock 'operations '(unlock-file))
(let* ((directory (make-temp-file "encoded-visit-unlock-timing-" t))
       (unicode (decode-coding-string (unibyte-string 99 97 102 195 169)
                                     'utf-8-unix))
       (old-file (expand-file-name (concat unicode "-old") directory))
       (input (expand-file-name (concat unicode "-input") directory))
       (file-name-coding-system 'utf-8-unix)
       (default-file-name-coding-system 'utf-8-unix)
       (create-lockfiles nil))
  (unwind-protect
      (progn
        (dolist (file (list old-file input))
          (let ((coding-system-for-write 'no-conversion))
            (write-region "abc" nil file nil 'silent)))
        (with-temp-buffer
          ;; Restore before with-temp-buffer's implicit kill/unlock too.
          (unwind-protect
              (progn
                (setq buffer-file-truename old-file)
                (let* ((ev-timing-events nil)
                       (ev-timing-unlock-count 0)
                       (coding-system-for-read 'ev-timing-utf8)
                       (set-auto-coding-function nil)
                       (file-coding-system-alist nil)
                       (format-alist nil)
                       (after-insert-file-functions nil)
                       (file-name-handler-alist
                        (cons (cons (concat "\\`" (regexp-quote directory) "/.*\\'")
                                    #'ev-timing-unlock)
                              file-name-handler-alist))
                       (result (insert-file-contents input t))
                       (late (encode-coding-string input file-name-coding-system)))
                  (list (nth 1 result) (multibyte-string-p input)
                        (nreverse ev-timing-events) file-name-coding-system
                        (list 'late-encoding (multibyte-string-p late)
                              (string-to-list (file-name-nondirectory late))
                              (string-bytes (file-name-nondirectory late)))
                        (equal buffer-file-name input)
                        (multibyte-string-p buffer-file-name)
                        (buffer-modified-p) buffer-saved-size (buffer-string))))
            (setq file-name-coding-system 'utf-8-unix))))
    ;; The post-read hook deliberately changed the binding. Every real cleanup
    ;; filesystem operation uses the original filename encoding again.
    (let ((file-name-coding-system 'utf-8-unix)
          (default-file-name-coding-system 'utf-8-unix))
      (ignore-errors (unlock-file old-file))
      (ignore-errors (unlock-file input))
      (delete-file old-file)
      (delete-file input)
      (delete-directory directory)))))"########,
        expect![[
            r########""OK (3 t ((post-enter 3 utf-8-unix) (post-exit iso-latin-1-unix) (unlock old iso-latin-1-unix t (99 97 102 233 45 111 108 100) 9) (unlock input iso-latin-1-unix nil (99 97 102 195 169 45 105 110 112 117 116) 11)) iso-latin-1-unix (late-encoding nil (99 97 102 233 45 105 110 112 117 116) 10) t t nil 3 \"abc\")""########
        ]],
    );
}

#[test]
fn visit_records_available_mtime_and_size() {
    // Already matches checked GNU on baseline130d; retain this behavior as a control.
    assert_oracle_parity_expect(
        r########"(progn
(let ((file (make-temp-file "available-visit-metadata-"))
      (stamp '(1 2 3 4000))
      (create-lockfiles nil))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "abc" nil file nil 'silent))
        (set-file-times file stamp)
        (with-temp-buffer
          (set-visited-file-modtime '(9 8 7 6000))
          (setq buffer-saved-size -77)
          (set-buffer-modified-p t)
          (let* ((coding-system-for-read 'utf-8-unix)
                 (format-alist nil) (after-insert-file-functions nil)
                 (count (nth 1 (insert-file-contents file t)))
                 (recorded (visited-file-modtime))
                 (before (verify-visited-file-modtime)))
            (with-temp-buffer
              (let ((coding-system-for-write 'no-conversion))
                (write-region "abcd" nil file nil 'silent)))
            (set-file-times file stamp)
            (list count recorded (time-equal-p recorded stamp)
                  before (verify-visited-file-modtime)
                  (buffer-modified-p) buffer-saved-size (buffer-string)))))
    (delete-file file))))"########,
        expect![[r########""OK (3 (1 2 3 4000) t t nil nil 3 \"abc\")""########]],
    );
}

#[test]
fn visit_filename_fallback_validates_raw_selected_coding_after_probe_unwind() {
    // Checked GNU runs the real file-coding-system-alist function callback.
    // On baseline130d, all eight missing cases skip it; existing-empty visits
    // expose three invalid selected CARs being coerced or silently discarded.
    // The five existing-empty atom/valid/nil controls already match GNU.
    // GNU validates selected coding only after decide_coding_unwind restores
    // the staged buffer (fileio.c:5073-5083); keep that phase boundary.
    assert_oracle_parity_expect(
        r########"(progn
(require 'cl-lib)
(let* ((directory (make-temp-file "missing-visit-fallback-" t))
       (missing (expand-file-name "missing" directory))
       (empty (expand-file-name "empty" directory)))
 (unwind-protect
  (progn
   (let ((coding-system-for-write 'utf-8-unix)) (write-region "" nil empty nil 'silent))
   (mapcar
    (lambda (file-case)
     (let ((file (cdr file-case)))
      (list (car file-case)
       (mapcar
        (lambda (case)
         (let ((answer (cadr case)) (events nil))
          (with-temp-buffer
           (buffer-enable-undo)
           (setq buffer-undo-list nil buffer-saved-size -77)
           (set-buffer-modified-p t)
           (let* ((coding-system-for-read nil)
                  (file-coding-system-alist '((".*" . mvf-coding-callback)))
                  (last-coding-system-used 'sentinel)
                  (outcome
                   (cl-letf (((symbol-function 'mvf-coding-callback)
                              (lambda (operation-args)
                               (push (list (car operation-args)
                                           (equal (nth 1 operation-args) file)
                                           (nth 2 operation-args)
                                           (length operation-args)
                                           enable-multibyte-characters
                                           (eq buffer-undo-list t)
                                           (buffer-size)) events)
                               answer)))
                    (condition-case err
                        (list 'count (nth 1 (insert-file-contents file t)))
                      (error (list 'error (car err)
                                   (when (memq (car err) '(coding-system-error wrong-type-argument))
                                    (cdr err))))))))
            (list (car case) outcome (nreverse events)
                  (equal buffer-file-name file) (buffer-modified-p)
                  buffer-file-coding-system buffer-file-coding-system-explicit
                  last-coding-system-used buffer-saved-size
                  enable-multibyte-characters (point) (buffer-string))))))
        '((unknown-atom mvf-unknown-coding)
          (string-atom "utf-8")
          (integer-atom 17)
          (unknown-car (mvf-unknown-coding . utf-8-unix))
          (string-car ("utf-8" . utf-8-unix))
          (integer-car (17 . utf-8-unix))
          (valid-cons (raw-text . utf-8-unix))
          (nil-control nil))))))
    (list (cons 'missing missing) (cons 'existing-empty empty))))
  (delete-directory directory t))))"########,
        expect![[
            r########""OK ((missing ((unknown-atom (error file-missing nil) ((insert-file-contents t t 6 nil t 0)) t nil utf-8-unix nil undecided 0 t 1 \"\") (string-atom (error file-missing nil) ((insert-file-contents t t 6 nil t 0)) t nil utf-8-unix nil undecided 0 t 1 \"\") (integer-atom (error file-missing nil) ((insert-file-contents t t 6 nil t 0)) t nil utf-8-unix nil undecided 0 t 1 \"\") (unknown-car (error coding-system-error (mvf-unknown-coding)) ((insert-file-contents t t 6 nil t 0)) nil t utf-8-unix nil sentinel -77 t 1 \"\") (string-car (error wrong-type-argument (symbolp \"utf-8\")) ((insert-file-contents t t 6 nil t 0)) nil t utf-8-unix nil sentinel -77 t 1 \"\") (integer-car (error wrong-type-argument (symbolp 17)) ((insert-file-contents t t 6 nil t 0)) nil t utf-8-unix nil sentinel -77 t 1 \"\") (valid-cons (error file-missing nil) ((insert-file-contents t t 6 nil t 0)) t nil raw-text-unix nil raw-text 0 nil 1 \"\") (nil-control (error file-missing nil) ((insert-file-contents t t 6 nil t 0)) t nil utf-8-unix nil undecided 0 t 1 \"\"))) (existing-empty ((unknown-atom (count 0) ((insert-file-contents t t 6 nil t 0)) t nil utf-8-unix nil undecided 0 t 1 \"\") (string-atom (count 0) ((insert-file-contents t t 6 nil t 0)) t nil utf-8-unix nil undecided 0 t 1 \"\") (integer-atom (count 0) ((insert-file-contents t t 6 nil t 0)) t nil utf-8-unix nil undecided 0 t 1 \"\") (unknown-car (error coding-system-error (mvf-unknown-coding)) ((insert-file-contents t t 6 nil t 0)) nil t utf-8-unix nil sentinel -77 t 1 \"\") (string-car (error wrong-type-argument (symbolp \"utf-8\")) ((insert-file-contents t t 6 nil t 0)) nil t utf-8-unix nil sentinel -77 t 1 \"\") (integer-car (error wrong-type-argument (symbolp 17)) ((insert-file-contents t t 6 nil t 0)) nil t utf-8-unix nil sentinel -77 t 1 \"\") (valid-cons (count 0) ((insert-file-contents t t 6 nil t 0)) t nil raw-text-unix nil raw-text 0 nil 1 \"\") (nil-control (count 0) ((insert-file-contents t t 6 nil t 0)) t nil utf-8-unix nil undecided 0 t 1 \"\"))))""########
        ]],
    );
}

#[test]
fn visit_missing_replace_implicit_coding_preserves_probe_state_and_unwind() {
    // GNU's release path stages existing failed-REPLACE text in unibyte
    // mode at the old point, then moves all of it back to the gap on unwind.
    // Valid fallback coding reinserts it at point 1; invalid selected coding
    // signals after unwind, leaving the buffer empty. Explicit coding skips
    // this probe, and the successful REPLACE control keeps its old point.
    assert_oracle_parity_expect(
        r########"(progn
(require 'cl-lib)
(let* ((directory (make-temp-file "missing-replace-implicit-" t))
       (missing (expand-file-name "missing" directory))
       (existing (expand-file-name "existing" directory)))
 (unwind-protect
  (progn
   (let ((coding-system-for-write 'utf-8-unix))
    (write-region "new\n" nil existing nil 'silent))
   (mapcar
    (lambda (case)
     (let ((file (if (eq (nth 1 case) 'existing) existing missing))
           (initial (nth 2 case))
           (explicit (nth 3 case))
           (answer (nth 4 case))
           (events nil))
      (with-temp-buffer
       (insert initial)
       (goto-char (if (string-empty-p initial) 1 2))
       (buffer-enable-undo)
       (setq buffer-undo-list nil buffer-saved-size -77)
       (set-buffer-modified-p t)
       (let* ((coding-system-for-read explicit)
              (set-auto-coding-function nil)
              (file-coding-system-alist '((".*" . mvri-coding)))
              (last-coding-system-used 'sentinel)
              (outcome
               (cl-letf (((symbol-function 'mvri-coding)
                          (lambda (operation-args)
                           (push (list 'fallback (car operation-args)
                                       (equal (nth 1 operation-args) file)
                                       (nth 2 operation-args) (nth 5 operation-args)
                                       (length operation-args)
                                       (buffer-string) (point)
                                       enable-multibyte-characters
                                       (eq buffer-undo-list t)
                                       (buffer-modified-p) buffer-saved-size)
                                 events)
                           answer)))
                (condition-case err
                    (list 'count (nth 1 (insert-file-contents file t nil nil t)))
                  (error (list 'error (car err)
                               (when (memq (car err) '(coding-system-error wrong-type-argument))
                                (cdr err))))))))
        (list (car case) outcome (nreverse events)
              (equal buffer-file-name file) (buffer-modified-p)
              buffer-file-coding-system buffer-file-coding-system-explicit
              last-coding-system-used buffer-saved-size
              enable-multibyte-characters (point) (buffer-string)
              (cond ((eq buffer-undo-list t) 'disabled)
                    ((null buffer-undo-list) 'empty) (t 'entries)))))))
    '((implicit-utf8 missing "old\n" nil (utf-8-unix . utf-8-unix))
      (implicit-raw missing "old\n" nil (raw-text . utf-8-unix))
      (implicit-nil missing "old\n" nil nil)
      (implicit-invalid-car missing "old\n" nil (mvri-unknown . utf-8-unix))
      (explicit-utf8-control missing "old\n" utf-8-unix (raw-text . utf-8-unix))
      (empty-implicit-control missing "" nil (utf-8-unix . utf-8-unix))
      (existing-replace-control existing "old\n" nil (utf-8-unix . utf-8-unix)))))
  (delete-directory directory t))))"########,
        expect![[
            r########""OK ((implicit-utf8 (error file-missing nil) ((fallback insert-file-contents t t nil 6 \"old\\n\" 2 nil t t -77)) t nil utf-8-unix nil utf-8-unix 4 t 1 \"old\\n\" entries) (implicit-raw (error file-missing nil) ((fallback insert-file-contents t t nil 6 \"old\\n\" 2 nil t t -77)) t nil raw-text-unix nil raw-text-unix 4 t 1 \"old\\n\" entries) (implicit-nil (error file-missing nil) ((fallback insert-file-contents t t nil 6 \"old\\n\" 2 nil t t -77)) t nil undecided-unix nil undecided-unix 4 t 1 \"old\\n\" entries) (implicit-invalid-car (error coding-system-error (mvri-unknown)) ((fallback insert-file-contents t t nil 6 \"old\\n\" 2 nil t t -77)) nil t utf-8-unix nil sentinel -77 t 1 \"\" empty) (explicit-utf8-control (error file-missing nil) nil t nil utf-8-unix (utf-8-unix) utf-8-unix 4 t 2 \"old\\n\" empty) (empty-implicit-control (error file-missing nil) ((fallback insert-file-contents t t nil 6 \"\" 1 nil t t -77)) t nil utf-8-unix nil utf-8-unix 0 t 1 \"\" empty) (existing-replace-control (count 3) ((fallback insert-file-contents t t t 6 \"old\\n\" 2 t nil t -77)) t nil utf-8-unix nil utf-8-unix 4 t 2 \"new\\n\" entries))""########
        ]],
    );
}
