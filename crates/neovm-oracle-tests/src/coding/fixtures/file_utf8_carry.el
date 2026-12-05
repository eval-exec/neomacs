;;; file_utf8_carry.el --- Shared file-gap preservation probes -*- lexical-binding: t; -*-

(defvar neomacs-r16-hook-events nil)

(defun neomacs-r16-property-snapshot ()
  "Summarize every non-nil text-property run without printing large buffers."
  (let ((pos (point-min)) runs)
    (while (< pos (point-max))
      (let ((next (next-property-change pos nil (point-max)))
            (props (text-properties-at pos)))
        (when props
          (push (list (- pos (point-min)) (- next (point-min)) props) runs))
        (setq pos next)))
    (setq runs (nreverse runs))
    (let ((n 0) first)
      (dolist (run runs)
        (when (< n 16) (push run first))
        (setq n (1+ n)))
      (list n (nreverse first) (md5 (prin1-to-string runs))))))

(defun neomacs-r16-buffer-snapshot ()
  "Capture text, coding, EOL and property observables with bounded output."
  (let* ((coding last-coding-system-used)
         (file-coding buffer-file-coding-system)
         (text (buffer-string))
         (size (length text)))
    (list size (string-bytes text) enable-multibyte-characters
          coding (coding-system-eol-type coding) file-coding (point)
          (md5 text nil nil 'utf-8-emacs)
          (string-to-list (substring text 0 (min size 8)))
          (string-to-list (substring text (max 0 (- size 8))))
          (and (<= size 48) (string-to-list text))
          (neomacs-r16-property-snapshot))))

(defun neomacs-r16-read-file-case (name raw &optional coding unibyte)
  "Write RAW bytes once, then insert them through the ordinary file-gap path."
  (let* ((temporary-file-directory
          (or (getenv "NEOVM_ORACLE_TEST_TMPDIR") temporary-file-directory))
         ;; The meaningful .el suffix exercises the same prefer-utf-8 rule as
         ;; the standard file-open row. Do not depend on an unknown default.
         (file (make-temp-file (concat "neomacs-r16-" (symbol-name name) "-")
                               nil ".el"))
         (file-coding-system-alist
          (cons '("\\.el\\'" . prefer-utf-8) file-coding-system-alist))
         (raw-size (length raw))
         (raw-md5 (md5 raw)))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region raw nil file nil 'silent))
          (with-temp-buffer
            (when unibyte (set-buffer-multibyte nil))
            (let ((coding-system-for-read coding))
              (let ((inserted (insert-file-contents file)))
                (list name raw-size raw-md5 (cadr inserted)
                      (neomacs-r16-buffer-snapshot)
                      (reverse neomacs-r16-hook-events))))))
      (when (file-exists-p file) (delete-file file)))))

(defun neomacs-r16-automatic-file-matrix ()
  (let ((prefix (string-as-unibyte (make-string 16384 ?a))))
    (list
     (neomacs-r16-read-file-case 'ascii (string-as-unibyte "alpha\nbeta\n"))
     (neomacs-r16-read-file-case 'unicode
                               (unibyte-string ?a #xc3 #xa9 #xf0 #x9f #x98 #x80 ?\n))
     (neomacs-r16-read-file-case 'crlf (string-as-unibyte "alpha\r\nbeta\r\n"))
     (neomacs-r16-read-file-case 'bom
                               (concat (unibyte-string #xef #xbb #xbf)
                                       (string-as-unibyte "alpha\n")))
     (neomacs-r16-read-file-case 'invalid-byte
                               (unibyte-string ?a #xff ?b ?\n))
     (neomacs-r16-read-file-case 'late-valid
                               (concat prefix (unibyte-string #xc3 #xa9)))
     (neomacs-r16-read-file-case 'late-partial
                               (concat prefix (unibyte-string #xe2 #x82)))
     (neomacs-r16-read-file-case 'late-invalid
                               (concat prefix (unibyte-string #x80)))
     (neomacs-r16-read-file-case 'extended-emacs-utf8
                               (unibyte-string ?a #xf8 #x88 #x80 #x80 #x80 ?\n)))))

(defun neomacs-r16-flags-and-translation-matrix ()
  ;; Valid non-ASCII input gives detection complete UTF-8 evidence, so these
  ;; controls exercise the eligibility guards rather than an absent proof.
  (let ((raw (unibyte-string ?a ?b #xc3 #xa9 ?\n))
        (table (make-translation-table-from-alist '((?a . ?A) (?b . ?B)))))
    (define-coding-system 'neomacs-r16-translated-utf8 "File-gap translation probe"
      :coding-type 'utf-8 :mnemonic ?R :eol-type 'unix
      :decode-translation-table table)
    (list
     (let ((disable-ascii-optimization t))
       (neomacs-r16-read-file-case 'disabled-ascii raw))
     (let ((inhibit-eol-conversion t))
       (neomacs-r16-read-file-case 'inhibited-eol
                                 (string-as-unibyte "ab\r\ncd\r\n")))
     (let ((inhibit-eol-conversion t))
       (neomacs-r16-read-file-case 'inhibited-eol-lf-unicode raw))
     (let ((standard-translation-table-for-decode table)
           (enable-character-translation t))
       (neomacs-r16-read-file-case 'standard-translation raw))
     (neomacs-r16-read-file-case 'registered-translation raw
                               'neomacs-r16-translated-utf8)
     (neomacs-r16-read-file-case 'raw-text
                               (unibyte-string ?a #xc3 #xa9 ?\r ?\n) 'raw-text)
     (neomacs-r16-read-file-case 'no-conversion
                               (unibyte-string ?a #xff ?\r ?\n) 'no-conversion)
     ;; This separate fallback control can carry non-nil charset runs. The
     ;; snapshot reports every run, not only visible character text.
     (neomacs-r16-read-file-case 'charset-emacs-mule
                               (encode-coding-string (string ?a #x3042 ?b) 'emacs-mule)
                               'emacs-mule))))

(defun neomacs-r16-unibyte-file-matrix ()
  (list
   (neomacs-r16-read-file-case 'unibyte-ascii
                             (string-as-unibyte "ab\n") nil t)
   (neomacs-r16-read-file-case 'unibyte-unicode
                             (unibyte-string ?a #xc3 #xa9 ?\r ?\n) nil t)
   (neomacs-r16-read-file-case 'unibyte-invalid
                             (unibyte-string ?a #xff ?b) nil t)))

(defun neomacs-r16-post-read (length)
  (push (list length (point) (buffer-size) enable-multibyte-characters
              (string-to-list (buffer-substring (point-min)
                                               (min (point-max) (+ (point-min) 8)))))
        neomacs-r16-hook-events)
  (save-excursion
    (insert "!")
    (put-text-property (point-min) (1+ (point-min)) 'neomacs-r16-hook t))
  (1+ length))

(defun neomacs-r16-post-read-file-matrix ()
  (define-coding-system 'neomacs-r16-hook-utf8 "File-gap post-read probe"
    :coding-type 'utf-8 :mnemonic ?R :eol-type 'unix
    :post-read-conversion 'neomacs-r16-post-read)
  (let ((neomacs-r16-hook-events nil))
    (neomacs-r16-read-file-case 'registered-post-read
                              (unibyte-string ?a #xc3 #xa9 ?\n)
                              'neomacs-r16-hook-utf8)))

(defun neomacs-r16-full-fixture-case (raw)
  (neomacs-r16-read-file-case 'file-open-bytecomp-fixture raw))

(defun neomacs-r16-public-matrix ()
  "Use the same absolute repository fixture path in GNU and every Neo arm."
  (let* ((fixture (or (getenv "NEOMACS_R16_FIXTURE")
                      (error "NEOMACS_R16_FIXTURE must name the shared exact fixture")))
         (raw (with-temp-buffer
                (set-buffer-multibyte nil)
                (insert-file-contents-literally fixture)
                (buffer-string))))
    ;; Read the ordinary fixture before publishing custom fallback codecs.
    (list (neomacs-r16-full-fixture-case raw)
          (neomacs-r16-automatic-file-matrix)
          (neomacs-r16-flags-and-translation-matrix)
          (neomacs-r16-unibyte-file-matrix)
          (neomacs-r16-post-read-file-matrix))))

;;; file_utf8_carry.el ends here
