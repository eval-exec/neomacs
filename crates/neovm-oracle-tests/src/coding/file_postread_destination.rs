//! FileGap restores the actual destination on normal and error exit.
//! Signed post-read deltas sample the hook-selected buffer BEFORE restoration.
//! Source: pinned GNU coding.c:8007,8020-8031 and7834-7847.
//! Generic file hooks must see the actual destination; object/string paths differ.
//! Exact forms and GNU printed outputs retained in postread-staged/provenance.json.
use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn file_postread_destination_generic_hooks_observe_actual_buffer() {
    assert_oracle_parity_expect(
        r####"(progn
(defvar df-pr-events nil)
(defvar df-pr-action nil)
(defvar df-pr-origin nil)
(defvar df-pr-other nil)
(defvar-local df-pr-local nil)
(defun df-pr-undo-shape (entries)
  (if (listp entries)
      (mapcar (lambda (entry)
                (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry))
              entries)
    entries))
(defun df-pr-before (beg end)
  (push (list 'before beg end (point) df-pr-local) df-pr-events))
(defun df-pr-after (beg end old)
  (push (list 'after beg end old (point) df-pr-local) df-pr-events))
(defun df-pr-post (n)
  (push (list 'post n (eq (current-buffer) df-pr-origin) df-pr-local
              (point) (point-min) (point-max)
              enable-multibyte-characters (eq buffer-undo-list t)
              (string-to-list (buffer-string))) df-pr-events)
  (cond
   ((eq df-pr-action 'insert) (insert "!"))
   ((eq df-pr-action 'outside)
    (put-text-property (point-min) (1+ (point-min)) 'df-pr-outside 'kept)
    (goto-char (point-max)) (insert "!"))
   ((eq df-pr-action 'move) (goto-char 2))
   ((eq df-pr-action 'signal) (error "df-postread-hook"))
   ((eq df-pr-action 'switch) (set-buffer df-pr-other)))
  (if (eq df-pr-action 'invalid) nil n))
(define-coding-system 'df-pr-utf8 "Actual file post-read destination"
  :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-raw "Actual raw file post-read destination"
  :coding-type 'raw-text :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-mule "Actual Mule file post-read destination"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(defun df-pr-case (coding base action unibyte)
  (let ((file (make-temp-file "df-pr-"))
        (other (generate-new-buffer " *df-pr-other*")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region (encode-coding-string (if unibyte (string #xe9) "ab") base)
                          nil file nil 'silent))
          (with-current-buffer other
            (insert "TARGET") (goto-char 3)
            (setq-local df-pr-local 'other-local)
            (add-hook 'after-change-functions #'df-pr-after nil t))
          (with-temp-buffer
            (when unibyte (set-buffer-multibyte nil))
            (insert "PRE" "SUFFIX") (goto-char 4)
            (buffer-enable-undo) (setq buffer-undo-list nil)
            (set-buffer-modified-p nil)
            (setq-local df-pr-local 'destination-local)
            (add-hook 'before-change-functions #'df-pr-before nil t)
            (add-hook 'after-change-functions #'df-pr-after nil t)
            (let* ((df-pr-origin (current-buffer))
                   (df-pr-other other)
                   (df-pr-action action)
                   (df-pr-events nil)
                   (coding-system-for-read coding)
                   (set-auto-coding-function nil)
                   (file-coding-system-alist nil)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file)))
                             (error (list 'error err)))))
              (list coding action unibyte result
                    (eq (current-buffer) df-pr-origin) (point) df-pr-local
                    (string-to-list (buffer-string))
                    (with-current-buffer df-pr-origin
                      (list (point) (string-to-list (buffer-string))
                            enable-multibyte-characters
                            (get-text-property (point-min) 'df-pr-outside)
                            (df-pr-undo-shape buffer-undo-list)))
                    (with-current-buffer other
                      (list (point) (string-to-list (buffer-string))
                            (eq buffer-undo-list t)))
                    (nreverse df-pr-events)))))
      (when (file-exists-p file) (delete-file file))
      (kill-buffer other))))
(list
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'identity nil)
 (df-pr-case 'df-pr-raw 'raw-text-unix 'identity nil)
 (df-pr-case 'df-pr-mule 'emacs-mule-unix 'identity nil)
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'identity t)))"####,
        expect![[
            r####""OK ((df-pr-utf8 identity nil (count 2) t 4 destination-local (80 82 69 97 98 83 85 70 70 73 88) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (after 4 6 0 4 destination-local))) (df-pr-raw identity nil (count 2) t 4 destination-local (80 82 69 97 98 83 85 70 70 73 88) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (after 4 6 0 4 destination-local))) (df-pr-mule identity nil (count 2) t 4 destination-local (80 82 69 97 98 83 85 70 70 73 88) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (after 4 6 0 4 destination-local))) (df-pr-utf8 identity t (count 2) t 4 destination-local (80 82 69 195 169 83 85 70 70 73 88) (4 (80 82 69 195 169 83 85 70 70 73 88) nil nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (after 4 6 0 4 destination-local))))""####
        ]],
    );
}

#[test]
fn file_postread_destination_side_effects_and_unwind() {
    assert_oracle_parity_expect(
        r####"(progn
(defvar df-pr-events nil)
(defvar df-pr-action nil)
(defvar df-pr-origin nil)
(defvar df-pr-other nil)
(defvar-local df-pr-local nil)
(defun df-pr-undo-shape (entries)
  (if (listp entries)
      (mapcar (lambda (entry)
                (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry))
              entries)
    entries))
(defun df-pr-before (beg end)
  (push (list 'before beg end (point) df-pr-local) df-pr-events))
(defun df-pr-after (beg end old)
  (push (list 'after beg end old (point) df-pr-local) df-pr-events))
(defun df-pr-post (n)
  (push (list 'post n (eq (current-buffer) df-pr-origin) df-pr-local
              (point) (point-min) (point-max)
              enable-multibyte-characters (eq buffer-undo-list t)
              (string-to-list (buffer-string))) df-pr-events)
  (cond
   ((eq df-pr-action 'insert) (insert "!"))
   ((eq df-pr-action 'outside)
    (put-text-property (point-min) (1+ (point-min)) 'df-pr-outside 'kept)
    (goto-char (point-max)) (insert "!"))
   ((eq df-pr-action 'move) (goto-char 2))
   ((eq df-pr-action 'signal) (error "df-postread-hook"))
   ((eq df-pr-action 'switch) (set-buffer df-pr-other)))
  (if (eq df-pr-action 'invalid) nil n))
(define-coding-system 'df-pr-utf8 "Actual file post-read destination"
  :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-raw "Actual raw file post-read destination"
  :coding-type 'raw-text :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-mule "Actual Mule file post-read destination"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(defun df-pr-case (coding base action unibyte)
  (let ((file (make-temp-file "df-pr-"))
        (other (generate-new-buffer " *df-pr-other*")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region (encode-coding-string (if unibyte (string #xe9) "ab") base)
                          nil file nil 'silent))
          (with-current-buffer other
            (insert "TARGET") (goto-char 3)
            (setq-local df-pr-local 'other-local)
            (add-hook 'after-change-functions #'df-pr-after nil t))
          (with-temp-buffer
            (when unibyte (set-buffer-multibyte nil))
            (insert "PRE" "SUFFIX") (goto-char 4)
            (buffer-enable-undo) (setq buffer-undo-list nil)
            (set-buffer-modified-p nil)
            (setq-local df-pr-local 'destination-local)
            (add-hook 'before-change-functions #'df-pr-before nil t)
            (add-hook 'after-change-functions #'df-pr-after nil t)
            (let* ((df-pr-origin (current-buffer))
                   (df-pr-other other)
                   (df-pr-action action)
                   (df-pr-events nil)
                   (coding-system-for-read coding)
                   (set-auto-coding-function nil)
                   (file-coding-system-alist nil)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file)))
                             (error (list 'error err)))))
              (list coding action unibyte result
                    (eq (current-buffer) df-pr-origin) (point) df-pr-local
                    (string-to-list (buffer-string))
                    (with-current-buffer df-pr-origin
                      (list (point) (string-to-list (buffer-string))
                            enable-multibyte-characters
                            (get-text-property (point-min) 'df-pr-outside)
                            (df-pr-undo-shape buffer-undo-list)))
                    (with-current-buffer other
                      (list (point) (string-to-list (buffer-string))
                            (eq buffer-undo-list t)))
                    (nreverse df-pr-events)))))
      (when (file-exists-p file) (delete-file file))
      (kill-buffer other))))
(list
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'insert nil)
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'outside nil)
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'move nil)
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'invalid nil)
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'signal nil)
 (df-pr-case 'df-pr-mule 'emacs-mule-unix 'insert nil)
 (df-pr-case 'df-pr-mule 'emacs-mule-unix 'signal nil)))"####,
        expect![[
            r####""OK ((df-pr-utf8 insert nil (count 3) t 5 destination-local (80 82 69 33 97 98 83 85 70 70 73 88) (5 (80 82 69 33 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (before 4 4 4 destination-local) (after 4 5 0 5 destination-local) (after 5 8 0 5 destination-local))) (df-pr-utf8 outside nil (error (wrong-type-argument inserted-chars 3)) t 13 destination-local (80 82 69 97 98 83 85 70 70 73 88 33) (13 (80 82 69 97 98 83 85 70 70 73 88 33) t kept ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (before 1 2 4 destination-local) (after 1 2 1 4 destination-local) (before 12 12 12 destination-local) (after 12 13 0 13 destination-local) (after 13 16 0 13 destination-local))) (df-pr-utf8 move nil (count 2) t 2 destination-local (80 82 69 97 98 83 85 70 70 73 88) (2 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (after 2 4 0 2 destination-local))) (df-pr-utf8 invalid nil (error (wrong-type-argument wholenump nil)) t 4 destination-local (80 82 69 97 98 83 85 70 70 73 88) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)))) (df-pr-utf8 signal nil (error (error \"df-postread-hook\")) t 4 destination-local (80 82 69 97 98 83 85 70 70 73 88) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)))) (df-pr-mule insert nil (count 3) t 5 destination-local (80 82 69 33 97 98 83 85 70 70 73 88) (5 (80 82 69 33 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (before 4 4 4 destination-local) (after 4 5 0 5 destination-local) (after 5 8 0 5 destination-local))) (df-pr-mule signal nil (error (error \"df-postread-hook\")) t 4 destination-local (80 82 69 97 98 83 85 70 70 73 88) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)))))""####
        ]],
    );
}

#[test]
fn file_postread_destination_selected_buffer_deltas_restore_destination() {
    assert_oracle_parity_expect(
        r####"(progn
(defvar df-pr-events nil)
(defvar df-pr-action nil)
(defvar df-pr-origin nil)
(defvar df-pr-other nil)
(defvar-local df-pr-local nil)
(defun df-pr-undo-shape (entries)
  (if (listp entries)
      (mapcar (lambda (entry)
                (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry))
              entries)
    entries))
(defun df-pr-before (beg end)
  (push (list 'before beg end (point) df-pr-local) df-pr-events))
(defun df-pr-after (beg end old)
  (push (list 'after beg end old (point) df-pr-local) df-pr-events))
(defun df-pr-post (n)
  (push (list 'post n (eq (current-buffer) df-pr-origin) df-pr-local
              (point) (point-min) (point-max)
              enable-multibyte-characters (eq buffer-undo-list t)
              (string-to-list (buffer-string))) df-pr-events)
  (cond
   ((eq df-pr-action 'insert) (insert "!"))
   ((eq df-pr-action 'outside)
    (put-text-property (point-min) (1+ (point-min)) 'df-pr-outside 'kept)
    (goto-char (point-max)) (insert "!"))
   ((eq df-pr-action 'move) (goto-char 2))
   ((eq df-pr-action 'signal) (error "df-postread-hook"))
   ((eq df-pr-action 'switch) (set-buffer df-pr-other)))
  (if (eq df-pr-action 'invalid) nil n))
(define-coding-system 'df-pr-utf8 "Actual file post-read destination"
  :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-raw "Actual raw file post-read destination"
  :coding-type 'raw-text :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-mule "Actual Mule file post-read destination"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(defun df-pr-case (coding base action unibyte)
  (let ((file (make-temp-file "df-pr-"))
        (other (generate-new-buffer " *df-pr-other*")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region (encode-coding-string (if unibyte (string #xe9) "ab") base)
                          nil file nil 'silent))
          (with-current-buffer other
            (insert "TARGET") (goto-char 3)
            (setq-local df-pr-local 'other-local)
            (add-hook 'after-change-functions #'df-pr-after nil t))
          (with-temp-buffer
            (when unibyte (set-buffer-multibyte nil))
            (insert "PRE" "SUFFIX") (goto-char 4)
            (buffer-enable-undo) (setq buffer-undo-list nil)
            (set-buffer-modified-p nil)
            (setq-local df-pr-local 'destination-local)
            (add-hook 'before-change-functions #'df-pr-before nil t)
            (add-hook 'after-change-functions #'df-pr-after nil t)
            (let* ((df-pr-origin (current-buffer))
                   (df-pr-other other)
                   (df-pr-action action)
                   (df-pr-events nil)
                   (coding-system-for-read coding)
                   (set-auto-coding-function nil)
                   (file-coding-system-alist nil)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file)))
                             (error (list 'error err)))))
              (list coding action unibyte result
                    (eq (current-buffer) df-pr-origin) (point) df-pr-local
                    (string-to-list (buffer-string))
                    (with-current-buffer df-pr-origin
                      (list (point) (string-to-list (buffer-string))
                            enable-multibyte-characters
                            (get-text-property (point-min) 'df-pr-outside)
                            (df-pr-undo-shape buffer-undo-list)))
                    (with-current-buffer other
                      (list (point) (string-to-list (buffer-string))
                            (eq buffer-undo-list t)))
                    (nreverse df-pr-events)))))
      (when (file-exists-p file) (delete-file file))
      (kill-buffer other))))
(list
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'switch nil)
 (df-pr-case 'df-pr-mule 'emacs-mule-unix 'switch nil)))"####,
        expect![[
            r####""OK ((df-pr-utf8 switch nil (error (wrong-type-argument inserted-chars -3)) t 4 destination-local (80 82 69 97 98 83 85 70 70 73 88) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)))) (df-pr-mule switch nil (error (wrong-type-argument inserted-chars -3)) t 4 destination-local (80 82 69 97 98 83 85 70 70 73 88) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)))))""####
        ]],
    );
}

#[test]
fn file_postread_destination_empty_flush_uses_actual_buffer_and_budget() {
    assert_oracle_parity_expect(
        r####"(progn
  ;; Exact registered program and internal definition from zero-budget-ccl-diagnostic.el.
  ;; Fresh decoder registers are zero, so the program writes one NUL and ends.
  (register-ccl-program 'df-zero-budget-ccl [1 3 16447 22])
  (define-coding-system-internal
    'df-zero-budget-coding ?C 'ccl nil nil nil nil nil nil 63 nil nil
    'unix 'df-zero-budget-ccl 'df-zero-budget-ccl nil)
  (defvar df-zero-budget-events nil)
  (defvar df-zero-budget-origin nil)
  (defvar-local df-zero-budget-local nil)
  (defun df-zero-budget-before (beg end)
    (push (list 'before beg end) df-zero-budget-events))
  (defun df-zero-budget-after (beg end old)
    (push (list 'after beg end old) df-zero-budget-events))
  (defun df-zero-budget-post (n)
    (push (list 'post n (eq (current-buffer) df-zero-budget-origin)
                df-zero-budget-local (point)
                (string-to-list (buffer-string)) (eq buffer-undo-list t))
          df-zero-budget-events)
    n)
  (coding-system-put 'df-zero-budget-coding :post-read-conversion
                     'df-zero-budget-post)
  (let ((file (make-temp-file "df-zero-budget-")))
    (unwind-protect
        (mapcar
         (lambda (zero)
           (with-temp-buffer
             (insert "PRE" "SUFFIX")
             (goto-char 4)
             (buffer-enable-undo)
             (setq buffer-undo-list nil)
             (set-buffer-modified-p nil)
             (setq-local df-zero-budget-local 'destination-local)
             (add-hook 'before-change-functions 'df-zero-budget-before nil t)
             (add-hook 'after-change-functions 'df-zero-budget-after nil t)
             (let ((coding-system-for-read 'df-zero-budget-coding)
                   (set-auto-coding-function nil)
                   (file-coding-system-alist nil)
                   (df-zero-budget-origin (current-buffer))
                   (df-zero-budget-events nil))
               (let ((n (nth 1 (insert-file-contents file nil 0 (and zero 0)))))
                 (list (if zero 'zero 'eof) n
                       (eq (current-buffer) df-zero-budget-origin)
                       df-zero-budget-local (point)
                       (string-to-list (buffer-string))
                       (nreverse df-zero-budget-events))))))
         '(t nil))
      (delete-file file))))"####,
        expect![[
            r####""OK ((zero 1 t destination-local 4 (80 82 69 0 83 85 70 70 73 88) ((post 1 t destination-local 4 (80 82 69 0 83 85 70 70 73 88) t))) (eof 1 t destination-local 4 (80 82 69 0 83 85 70 70 73 88) ((before 4 4) (post 1 t destination-local 4 (80 82 69 0 83 85 70 70 73 88) t) (after 4 5 0))))""####
        ]],
    );
}

#[test]
fn file_postread_destination_after_change_preserves_selected_buffer() {
    assert_oracle_parity_expect(
        r####"(progn
(defvar df-pr-events nil)
(defvar df-pr-action nil)
(defvar df-pr-origin nil)
(defvar df-pr-other nil)
(defvar-local df-pr-local nil)
(defun df-pr-undo-shape (entries)
  (if (listp entries)
      (mapcar (lambda (entry)
                (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry))
              entries)
    entries))
(defun df-pr-before (beg end)
  (push (list 'before beg end (point) df-pr-local) df-pr-events))
(defun df-pr-after (beg end old)
  (push (list 'after beg end old (point) df-pr-local) df-pr-events))
(defun df-pr-post (n)
  (push (list 'post n (eq (current-buffer) df-pr-origin) df-pr-local
              (point) (point-min) (point-max)
              enable-multibyte-characters (eq buffer-undo-list t)
              (string-to-list (buffer-string))) df-pr-events)
  (cond
   ((eq df-pr-action 'insert) (insert "!"))
   ((eq df-pr-action 'outside)
    (put-text-property (point-min) (1+ (point-min)) 'df-pr-outside 'kept)
    (goto-char (point-max)) (insert "!"))
   ((eq df-pr-action 'move) (goto-char 2))
   ((eq df-pr-action 'signal) (error "df-postread-hook"))
   ((eq df-pr-action 'switch) (set-buffer df-pr-other)))
  (if (eq df-pr-action 'invalid) nil n))
(define-coding-system 'df-pr-utf8 "Actual file post-read destination"
  :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-raw "Actual raw file post-read destination"
  :coding-type 'raw-text :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-mule "Actual Mule file post-read destination"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(defun df-pr-case (coding base action unibyte)
  (let ((file (make-temp-file "df-pr-"))
        (other (generate-new-buffer " *df-pr-other*")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region (encode-coding-string (if unibyte (string #xe9) "ab") base)
                          nil file nil 'silent))
          (with-current-buffer other
            (insert "TARGET") (goto-char 3)
            (setq-local df-pr-local 'other-local)
            (add-hook 'after-change-functions #'df-pr-after nil t))
          (with-temp-buffer
            (when unibyte (set-buffer-multibyte nil))
            (insert "PRE" "SUFFIX") (goto-char 4)
            (buffer-enable-undo) (setq buffer-undo-list nil)
            (set-buffer-modified-p nil)
            (setq-local df-pr-local 'destination-local)
            (add-hook 'before-change-functions #'df-pr-before nil t)
            (add-hook 'after-change-functions #'df-pr-after nil t)
            (let* ((df-pr-origin (current-buffer))
                   (df-pr-other other)
                   (df-pr-action action)
                   (df-pr-events nil)
                   (coding-system-for-read coding)
                   (set-auto-coding-function nil)
                   (file-coding-system-alist nil)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file)))
                             (error (list 'error err)))))
              (list coding action unibyte result
                    (eq (current-buffer) df-pr-origin) (point) df-pr-local
                    (string-to-list (buffer-string))
                    (with-current-buffer df-pr-origin
                      (list (point) (string-to-list (buffer-string))
                            enable-multibyte-characters
                            (get-text-property (point-min) 'df-pr-outside)
                            (df-pr-undo-shape buffer-undo-list)))
                    (with-current-buffer other
                      (list (point) (string-to-list (buffer-string))
                            (eq buffer-undo-list t)))
                    (nreverse df-pr-events)))))
      (when (file-exists-p file) (delete-file file))
      (kill-buffer other))))
;; Preserve the existing post-read identity path. Only file after-change switches.
(defun df-pr-after (beg end old)
  (push (list 'after beg end old (point) df-pr-local) df-pr-events)
  (when (eq df-pr-action 'switch-after)
    (set-buffer df-pr-other)))
(list
 (df-pr-case 'df-pr-utf8 'utf-8-unix 'switch-after nil)
 (df-pr-case 'df-pr-raw 'raw-text-unix 'switch-after nil)
 (df-pr-case 'df-pr-mule 'emacs-mule-unix 'switch-after nil)))"####,
        expect![[
            r####""OK ((df-pr-utf8 switch-after nil (count 2) nil 3 other-local (84 65 82 71 69 84) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (after 4 6 0 4 destination-local))) (df-pr-raw switch-after nil (count 2) nil 3 other-local (84 65 82 71 69 84) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (after 4 6 0 4 destination-local))) (df-pr-mule switch-after nil (count 2) nil 3 other-local (84 65 82 71 69 84) (4 (80 82 69 97 98 83 85 70 70 73 88) t nil ((4 . 6) (t . TIME))) (3 (84 65 82 71 69 84) t) ((before 4 4 4 destination-local) (post 2 t destination-local 4 1 12 t t (80 82 69 97 98 83 85 70 70 73 88)) (after 4 6 0 4 destination-local))))""####
        ]],
    );
}

#[test]
fn file_postread_destination_deferred_after_change_keeps_logical_endpoints() {
    assert_oracle_parity_expect(
        r####"(progn
  ;; combine-after-change-calls is GNU's subr.el macro (5622-5638): it
  ;; binds the flag only around BODY and calls combine-after-change-execute
  ;; in unwind-protect cleanup. No modification-hook bindings change in BODY.
  (defvar df-deferred-events nil)
  (defun df-deferred-after (beg end old)
    (push (list 'after beg end old (point)) df-deferred-events))
  (defun df-deferred-post (n)
    (push (list 'post n (point) (string-to-list (buffer-string)))
          df-deferred-events)
    (goto-char (point-max))
    (insert "!")
    n)
  (define-coding-system 'df-deferred-utf8 "Deferred FileGap post-read"
    :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
    :post-read-conversion 'df-deferred-post)
  (define-coding-system 'df-deferred-mule "Deferred Mule FileGap control"
    :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
    :post-read-conversion 'df-deferred-post)
  (defun df-deferred-case (coding base)
    (let ((file (make-temp-file "df-deferred-")))
      (unwind-protect
          (progn
            (let ((coding-system-for-write 'no-conversion))
              (write-region (encode-coding-string "ab" base)
                            nil file nil 'silent))
            (with-temp-buffer
              (insert "PRE" "SUFFIX")
              (goto-char 4)
              (add-hook 'after-change-functions 'df-deferred-after nil t)
              (let* ((coding-system-for-read coding)
                     (set-auto-coding-function nil)
                     (file-coding-system-alist nil)
                     (before-change-functions nil)
                     (df-deferred-events nil)
                     (result
                      (combine-after-change-calls
                        (condition-case err
                            (list 'count (nth 1 (insert-file-contents file)))
                          (error (list 'error err))))))
                (list coding result (point)
                      (string-to-list (buffer-string))
                      (nreverse df-deferred-events)))))
        (delete-file file))))
  (list
   (df-deferred-case 'df-deferred-utf8 'utf-8-unix)
   (df-deferred-case 'df-deferred-mule 'emacs-mule-unix)))"####,
        expect![[
            r####""OK ((df-deferred-utf8 (error (wrong-type-argument inserted-chars 3)) 13 (80 82 69 97 98 83 85 70 70 73 88 33) ((post 2 4 (80 82 69 97 98 83 85 70 70 73 88)) (after 12 16 0 13))) (df-deferred-mule (error (wrong-type-argument inserted-chars 3)) 13 (80 82 69 97 98 83 85 70 70 73 88 33) ((post 2 4 (80 82 69 97 98 83 85 70 70 73 88)) (after 12 16 0 13))))""####
        ]],
    );
}

#[test]
fn file_postread_destination_visit_mode_empty_gate_and_logical_count() {
    assert_oracle_parity_expect(
        r####"(progn
(defvar df-pr-events nil)
(defvar df-pr-action nil)
(defvar df-pr-origin nil)
(defvar df-pr-other nil)
(defvar-local df-pr-local nil)
(defun df-pr-undo-shape (entries)
  (if (listp entries)
      (mapcar (lambda (entry)
                (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry))
              entries)
    entries))
(defun df-pr-before (beg end)
  (push (list 'before beg end (point) df-pr-local) df-pr-events))
(defun df-pr-after (beg end old)
  (push (list 'after beg end old (point) df-pr-local) df-pr-events))
(defun df-pr-post (n)
  (push (list 'post n (eq (current-buffer) df-pr-origin) df-pr-local
              (point) (point-min) (point-max)
              enable-multibyte-characters (eq buffer-undo-list t)
              (string-to-list (buffer-string))) df-pr-events)
  (cond
   ((eq df-pr-action 'insert) (insert "!"))
   ((eq df-pr-action 'outside)
    (put-text-property (point-min) (1+ (point-min)) 'df-pr-outside 'kept)
    (goto-char (point-max)) (insert "!"))
   ((eq df-pr-action 'move) (goto-char 2))
   ((eq df-pr-action 'signal) (error "df-postread-hook"))
   ((eq df-pr-action 'switch) (set-buffer df-pr-other)))
  (if (eq df-pr-action 'invalid) nil n))
(define-coding-system 'df-pr-utf8 "Actual file post-read destination"
  :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-raw "Actual raw file post-read destination"
  :coding-type 'raw-text :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-mule "Actual Mule file post-read destination"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-visit-raw "Visit raw destination mode"
 :coding-type 'raw-text :mnemonic ?R :eol-type 'unix :for-unibyte t
 :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-visit-utf8-unibyte "Visit decoded storage mode"
 :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
 :for-unibyte t :post-read-conversion #'df-pr-post)
(define-coding-system 'df-pr-visit-utf8-unibyte-no-post "Visit decoded storage without post"
 :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
 :for-unibyte t)
(defun df-pr-visit-case (coding text)
 (let ((file (make-temp-file "df-pr-visit-")))
  (unwind-protect
   (progn
    (let ((coding-system-for-write 'no-conversion))
     (write-region (encode-coding-string text 'utf-8-unix) nil file nil 'silent))
    (with-temp-buffer
     (setq-local df-pr-local 'destination-local)
     (add-hook 'before-change-functions #'df-pr-before nil t)
     (add-hook 'after-change-functions #'df-pr-after nil t)
     (let* ((df-pr-origin (current-buffer)) (df-pr-action 'identity)
            (df-pr-events nil) (coding-system-for-read coding)
            (set-auto-coding-function nil) (file-coding-system-alist nil)
            (result (condition-case err
              (list 'count (nth 1 (insert-file-contents file t)))
              (error (list 'error err)))))
      (list coding (string-to-list text) result (point) enable-multibyte-characters
            (string-to-list (buffer-string)) (equal buffer-file-name file)
            (nreverse df-pr-events)))))
   (delete-file file))))
(list (df-pr-visit-case 'df-pr-utf8 "ab")
      (df-pr-visit-case 'df-pr-utf8 "")
      (df-pr-visit-case 'df-pr-visit-raw "ab")
      (df-pr-visit-case 'df-pr-visit-raw "")
      (df-pr-visit-case 'df-pr-visit-utf8-unibyte (string #xe9))
      (df-pr-visit-case 'df-pr-visit-utf8-unibyte "")
      (df-pr-visit-case 'df-pr-visit-utf8-unibyte-no-post (string #xe9))
      (df-pr-visit-case 'df-pr-visit-utf8-unibyte-no-post "")))"####,
        expect![[
            r####""OK ((df-pr-utf8 (97 98) (count 2) 1 t (97 98) t ((post 2 t destination-local 1 1 3 t t (97 98)))) (df-pr-utf8 nil (count 0) 1 t nil t nil) (df-pr-visit-raw (97 98) (count 2) 1 nil (97 98) t ((post 2 t destination-local 1 1 3 nil t (97 98)))) (df-pr-visit-raw nil (count 0) 1 nil nil t nil) (df-pr-visit-utf8-unibyte (233) (count 1) 1 nil (195 169) t ((post 1 t destination-local 1 1 3 nil t (195 169)))) (df-pr-visit-utf8-unibyte nil (count 0) 1 nil nil t nil) (df-pr-visit-utf8-unibyte-no-post (233) (count 1) 1 nil (195 169) t nil) (df-pr-visit-utf8-unibyte-no-post nil (count 0) 1 nil nil t nil))""####
        ]],
    );
}
