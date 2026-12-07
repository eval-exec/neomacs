//! Review regressions observed on the checked GNU Emacs 31.1/a360712c9d
//! linux-gtk3 oracle on 2026-12-06; each expectation is rerun in VERIFY.
//! GNU fileio.c5094-5097 uses the full setter for empty raw visits.
//! coding.c8007-8031 restores file post-read undo/current on nonlocal exit.
use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn file_postread_review_empty_raw_indirect() {
    assert_oracle_parity_expect(
        r########"(let ((file (make-temp-file "df-empty-indirect-"))
      (base (generate-new-buffer " *df-empty-indirect-base*"))
      child)
  (unwind-protect
      (progn
        (setq child (make-indirect-buffer base " *df-empty-indirect-child*"))
        (with-current-buffer child
          (setq buffer-undo-list (list nil))
          (setq buffer-file-coding-system 'utf-16le-with-signature)
          (setq last-coding-system-used 'utf-16be-with-signature)
          (let* ((coding-system-for-read 'raw-text-unix)
                 (set-auto-coding-function nil)
                 (file-coding-system-alist nil)
                 (result (condition-case err
                             (list 'count (nth 1 (insert-file-contents file t)))
                           (error (list 'error err)))))
            (list result enable-multibyte-characters buffer-undo-list
                  last-coding-system-used buffer-file-coding-system
                  (null buffer-file-name) (point) (point-max)
                  (with-current-buffer base enable-multibyte-characters)))))
    (when (buffer-live-p child) (kill-buffer child))
    (when (buffer-live-p base) (kill-buffer base))
    (delete-file file)))"########,
        expect![[
            r########""OK ((error (error \"Cannot do file visiting in an indirect buffer\")) t (nil) utf-16be-with-signature utf-16le-with-signature t 1 1 t)""########
        ]],
    );
}

#[test]
fn file_postread_review_empty_raw_undo_child() {
    assert_oracle_parity_expect(
        r########"(let ((file (make-temp-file "df-empty-visit-"))
      (base (generate-new-buffer " *df-empty-visit-base*"))
      child)
  (unwind-protect
      (progn
        (setq child (make-indirect-buffer base " *df-empty-visit-child*"))
        (with-current-buffer base
          (setq buffer-undo-list (list nil))
          (setq buffer-file-coding-system 'utf-16le-with-signature)
          (setq last-coding-system-used 'utf-16be-with-signature)
          (let* ((coding-system-for-read 'raw-text-unix)
                 (set-auto-coding-function nil)
                 (file-coding-system-alist nil)
                 (result (condition-case err
                             (list 'count (nth 1 (insert-file-contents file t)))
                           (error (list 'error err)))))
            (list result enable-multibyte-characters buffer-undo-list
                  last-coding-system-used buffer-file-coding-system
                  (equal buffer-file-name file) (point) (point-max)
                  (with-current-buffer child
                    (list enable-multibyte-characters (point) (point-max)))))))
    (when (buffer-live-p child) (kill-buffer child))
    (when (buffer-live-p base) (kill-buffer base))
    (delete-file file)))"########,
        expect![[
            r########""OK ((count 0) nil ((apply set-buffer-multibyte t) nil) raw-text-unix utf-16le-with-signature-unix t 1 1 (nil 1 1))""########
        ]],
    );
}

#[test]
fn file_postread_review_empty_visit_coding_state() {
    assert_oracle_parity_expect(
        r########"(let ((file (make-temp-file "df-empty-coding-")))
  (unwind-protect
      (mapcar
       (lambda (coding)
         (with-temp-buffer
           (setq buffer-undo-list nil)
           (setq buffer-file-coding-system 'utf-16le-with-signature)
           (setq last-coding-system-used 'utf-16be-with-signature)
           (let* ((coding-system-for-read coding)
                  (set-auto-coding-function nil)
                  (file-coding-system-alist nil)
                  (result (condition-case err
                              (list 'count (nth 1 (insert-file-contents file t)))
                            (error (list 'error err)))))
             (list coding result enable-multibyte-characters buffer-undo-list
                   last-coding-system-used buffer-file-coding-system
                   (equal buffer-file-name file) (point) (point-max)))))
       '(utf-8-unix raw-text-unix no-conversion))
    (delete-file file)))"########,
        expect![[
            r########""OK ((utf-8-unix (count 0) t nil utf-8-unix utf-16le-with-signature-unix t 1 1) (raw-text-unix (count 0) nil nil raw-text-unix utf-16le-with-signature-unix t 1 1) (no-conversion (count 0) nil nil no-conversion utf-16le-with-signature-unix t 1 1))""########
        ]],
    );
}

#[test]
fn file_postread_review_throw() {
    assert_oracle_parity_expect(
        r########"(progn
(defvar df-rthrow-origin nil)
(defvar df-rthrow-events nil)
(defun df-rthrow-before (beg end)
  (push (list 'before beg end (point)) df-rthrow-events))
(defun df-rthrow-after (beg end old)
  (push (list 'after beg end old (point)) df-rthrow-events))
(defun df-rthrow-post (n)
  (push (list 'post n (eq (current-buffer) df-rthrow-origin)
              (point) (eq buffer-undo-list t)) df-rthrow-events)
  (insert "!")
  (throw 'df-rthrow-exit 'escaped))
(defun df-rthrow-undo (entries)
  (if (listp entries)
      (mapcar (lambda (entry)
                (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry))
              entries)
    entries))
(define-coding-system 'df-rthrow-utf8 "File post-read throw"
  :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-rthrow-post)
(define-coding-system 'df-rthrow-raw "File post-read throw"
  :coding-type 'raw-text :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-rthrow-post)
(define-coding-system 'df-rthrow-mule "File post-read throw"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-rthrow-post)
(let ((file (make-temp-file "df-post-throw-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "ab" nil file nil 'silent))
        (mapcar
         (lambda (coding)
           (with-temp-buffer
             (buffer-enable-undo)
             (insert "PRE" "SUFFIX") (goto-char 4)
             (set-buffer-modified-p nil)
             (setq buffer-undo-list nil)
             (let* ((df-rthrow-origin (current-buffer)) (df-rthrow-events nil)
                    (coding-system-for-read coding)
                    (before-change-functions (list #'df-rthrow-before))
                    (after-change-functions (list #'df-rthrow-after))
                    (result (catch 'df-rthrow-exit
                              (list 'returned (nth 1 (insert-file-contents file))))))
               (list coding result (eq (current-buffer) df-rthrow-origin)
                     (point) (buffer-string) (df-rthrow-undo buffer-undo-list)
                     (nreverse df-rthrow-events)))))
         '(df-rthrow-utf8 df-rthrow-raw df-rthrow-mule)))
    (delete-file file))))
"########,
        expect![[
            r########""OK ((df-rthrow-utf8 escaped t 5 \"PRE!abSUFFIX\" ((4 . 6) (t . TIME)) ((before 4 4 4) (post 2 t 4 t) (before 4 4 4) (after 4 5 0 5))) (df-rthrow-raw escaped t 5 \"PRE!abSUFFIX\" ((4 . 6) (t . TIME)) ((before 4 4 4) (post 2 t 4 t) (before 4 4 4) (after 4 5 0 5))) (df-rthrow-mule escaped t 5 \"PRE!abSUFFIX\" ((4 . 6) (t . TIME)) ((before 4 4 4) (post 2 t 4 t) (before 4 4 4) (after 4 5 0 5))))""########
        ]],
    );
}

#[test]
fn file_postread_review_immediate_overlay_endpoints() {
    assert_oracle_parity_expect(
        r########"(progn
(defvar df-ro-events nil)
(defun df-ro-overlay (overlay after beg end &optional old)
  (push (list after beg end old (point) (point-max)) df-ro-events))
(defun df-ro-post (n)
  (goto-char (point-max))
  n)
(define-coding-system 'df-ro-utf8 "Logical file overlay endpoints"
  :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-ro-post)
(define-coding-system 'df-ro-raw "Logical file overlay endpoints"
  :coding-type 'raw-text :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-ro-post)
(define-coding-system 'df-ro-mule "Logical file overlay endpoints"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-ro-post)
(let ((file (make-temp-file "df-post-overlay-")))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "ab" nil file nil 'silent))
        (mapcar
         (lambda (coding)
           (with-temp-buffer
             (insert "PRE" "SUFFIX") (goto-char 4)
             (let ((overlay (make-overlay (point-min) (point-max) nil nil t))
                   (df-ro-events nil) (coding-system-for-read coding))
               (overlay-put overlay 'modification-hooks (list #'df-ro-overlay))
               (let ((result (condition-case err
                                 (list 'count (nth 1 (insert-file-contents file)))
                               (error (list 'error err)))))
                 (list coding result (point) (point-max) (buffer-string)
                       (overlay-start overlay) (overlay-end overlay)
                       (nreverse df-ro-events))))))
         '(df-ro-utf8 df-ro-raw df-ro-mule)))
    (delete-file file))))
"########,
        expect![[
            r########""OK ((df-ro-utf8 (error (wrong-type-argument inserted-chars 2)) 12 12 \"PREabSUFFIX\" 1 12 ((nil 4 4 nil 4 10) (t 12 14 0 12 12))) (df-ro-raw (error (wrong-type-argument inserted-chars 2)) 12 12 \"PREabSUFFIX\" 1 12 ((nil 4 4 nil 4 10) (t 12 14 0 12 12))) (df-ro-mule (error (wrong-type-argument inserted-chars 2)) 12 12 \"PREabSUFFIX\" 1 12 ((nil 4 4 nil 4 10) (t 12 14 0 12 12))))""########
        ]],
    );
}
