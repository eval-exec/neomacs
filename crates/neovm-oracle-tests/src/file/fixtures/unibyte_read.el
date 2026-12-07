;;; unibyte_read.el --- Unibyte file-read contract -*- lexical-binding: t; -*-

(defvar neomacs-unibyte-read-events nil)

(defun neomacs-unibyte-read-hook (length)
  (setq neomacs-unibyte-read-events
        (cons (list 'post-read length enable-multibyte-characters)
              neomacs-unibyte-read-events))
  length)

(defun neomacs-unibyte-read-auto (_file length)
  (setq neomacs-unibyte-read-events
        (cons (list 'auto length enable-multibyte-characters
                    (string-to-list (buffer-string)))
              neomacs-unibyte-read-events))
  'utf-8-dos)

(defun neomacs-unibyte-read-case (label bytes coding &optional prefix visit replace)
  (let* ((temporary-file-directory
          (or (getenv "NEOVM_ORACLE_TEST_TMPDIR") temporary-file-directory))
         (file (make-temp-file "neomacs-unibyte-read-" nil ".unibyte"))
         (neomacs-unibyte-read-events nil))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region bytes nil file nil 'silent))
          (with-temp-buffer
            (set-buffer-multibyte nil)
            (when prefix (insert prefix))
            (let* ((coding-system-for-read coding)
                   (result (insert-file-contents file visit nil nil replace)))
              (list label (cadr result) enable-multibyte-characters
                    (string-to-list (buffer-string))
                    last-coding-system-used buffer-file-coding-system
                    (point) (and buffer-file-name t)
                    (reverse neomacs-unibyte-read-events)))))
      (when (file-exists-p file) (delete-file file)))))

(defun neomacs-unibyte-file-read-automatic ()
  (let ((set-auto-coding-function nil)
        (file-coding-system-alist '(("\\.unibyte\\'" . prefer-utf-8))))
    (list
     (neomacs-unibyte-read-case 'lf (unibyte-string ?a ?b ?\n) nil)
     (neomacs-unibyte-read-case 'crlf (unibyte-string ?a #xc3 #xa9 ?\r ?\n) nil)
     (neomacs-unibyte-read-case 'cr (unibyte-string ?a #xff ?\r) nil)
     (neomacs-unibyte-read-case 'no-eol (unibyte-string ?a #xff ?b) nil)
     (neomacs-unibyte-read-case 'nonempty (unibyte-string #xff ?\r ?\n) nil "P"))))

(defun neomacs-unibyte-file-read-explicit ()
  (define-coding-system-alias 'neomacs-unibyte-utf8-dos 'utf-8-dos)
  (define-coding-system-alias 'neomacs-unibyte-raw-dos 'raw-text-dos)
  (let ((bytes (unibyte-string #xc3 #xa9 #xff ?\r ?\n))
        (set-auto-coding-function nil)
        (file-coding-system-alist nil))
    (list
     (neomacs-unibyte-read-case 'utf8-dos bytes 'utf-8-dos)
     (neomacs-unibyte-read-case 'utf8-alias bytes 'neomacs-unibyte-utf8-dos)
     (neomacs-unibyte-read-case 'raw-alias bytes 'neomacs-unibyte-raw-dos)
     (neomacs-unibyte-read-case 'no-conversion bytes 'no-conversion)
     (neomacs-unibyte-read-case 'binary bytes 'binary)
     (neomacs-unibyte-read-case 'utf16-raw
                               (unibyte-string #xfe #xff 0 ?a ?\r ?\n)
                               'utf-16be-with-signature-dos)
     (let ((inhibit-eol-conversion t))
       (neomacs-unibyte-read-case 'inhibit-eol bytes 'utf-8-dos)))))

(defun neomacs-unibyte-file-read-selection ()
  (define-coding-system 'neomacs-unibyte-hook-utf8 "UTF-8 hook discarded by raw-text selection"
    :coding-type 'utf-8 :mnemonic ?U :eol-type 'dos
    :post-read-conversion 'neomacs-unibyte-read-hook)
  (define-coding-system 'neomacs-unibyte-hook-raw "Raw-text hook retained"
    :coding-type 'raw-text :mnemonic ?R :eol-type 'dos
    :post-read-conversion 'neomacs-unibyte-read-hook)
  (let ((bytes (unibyte-string #xc3 #xa9 ?\r ?\n))
        (set-auto-coding-function 'neomacs-unibyte-read-auto)
        (file-coding-system-alist '(("\\.unibyte\\'" . utf-8-unix))))
    (list
     (neomacs-unibyte-read-case 'auto-empty bytes nil)
     (neomacs-unibyte-read-case 'auto-nonempty bytes nil "P")
     (neomacs-unibyte-read-case 'explicit-bypasses-auto bytes 'utf-8-unix)
     (neomacs-unibyte-read-case 'utf8-hook-suppressed bytes 'neomacs-unibyte-hook-utf8)
     (neomacs-unibyte-read-case 'raw-hook-retained bytes 'neomacs-unibyte-hook-raw))))

(defun neomacs-unibyte-file-read-visit-replace ()
  (let ((set-auto-coding-function nil)
        (file-coding-system-alist '(("\\.unibyte\\'" . prefer-utf-8)))
        (bytes (unibyte-string #xff ?\r ?\n)))
    (list
     (neomacs-unibyte-read-case 'visit bytes nil nil t)
     (neomacs-unibyte-read-case 'replace bytes nil "old" nil t)
     (neomacs-unibyte-read-case 'visit-replace bytes nil "old" t t)
     (neomacs-unibyte-read-case 'replace-identical bytes nil
                               (unibyte-string #xff ?\n) nil t))))
