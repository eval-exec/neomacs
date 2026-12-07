//! Ordinary file reads observe modification preparation before source acquisition.
//! Pinned GNU a360712c9d27; direct pairs were attested on linux-gtk3 at baseline84f.
//! Generic post-read destination identity remains a separate diagnostic.
use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn file_read_preparation_opened_descriptor_payload_after_preparation() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-order-file nil)
(defvar df-order-action nil)
(defvar df-order-new nil)
(defvar df-order-code nil)
(defvar df-order-events nil)
(defvar df-order-other nil)
(defun df-order-write (text file coding)
  (let ((coding-system-for-write 'no-conversion))
    (write-region (encode-coding-string text coding) nil file nil 'silent)))
(defun df-order-before (beg end)
  (push (list 'before beg end (point)) df-order-events)
  (cond
   ((eq df-order-action 'rewrite) (df-order-write df-order-new df-order-file df-order-code))
   ((eq df-order-action 'rename)
    (rename-file df-order-file (concat df-order-file ".old"))
    (df-order-write df-order-new df-order-file df-order-code))
   ((eq df-order-action 'unlink) (delete-file df-order-file))
   ((eq df-order-action 'point) (goto-char 2))
   ((eq df-order-action 'narrow) (narrow-to-region 2 8))
   ((eq df-order-action 'multi) (set-buffer-multibyte t))
   ((eq df-order-action 'unibyte) (set-buffer-multibyte nil))
   ((eq df-order-action 'switch) (set-buffer df-order-other))
   ((eq df-order-action 'coding) (setq coding-system-for-read 'no-conversion))
   ((eq df-order-action 'signal) (error "df-order-before"))))
(defun df-order-after (beg end old)
  (push (list 'after beg end old (point)) df-order-events))
(defun df-order-auto (_file n)
  (push (list 'auto n (string-to-list (buffer-string))) df-order-events)
  'utf-8-unix)
(defun df-order-case (label coding old new action beg end empty unibyte auto)
  (let ((file (make-temp-file "df-order-"))
        (other (generate-new-buffer " *df-order-other*")))
    (unwind-protect
        (progn
          (df-order-write old file (or coding 'utf-8-unix))
          (with-current-buffer other
            (insert "TARGET") (goto-char 3)
            (add-hook 'before-change-functions #'df-order-before nil t)
            (add-hook 'after-change-functions #'df-order-after nil t))
          (with-temp-buffer
            (when unibyte (set-buffer-multibyte nil))
            (unless empty (insert "PRE" "SUFFIX") (goto-char 4))
            (add-hook 'before-change-functions #'df-order-before nil t)
            (add-hook 'after-change-functions #'df-order-after nil t)
            (let* ((origin (current-buffer))
                   (df-order-file file)
                   (df-order-action action)
                   (df-order-code (or coding 'utf-8-unix))
                   (df-order-new new)
                   (df-order-other other)
                   (df-order-events nil)
                   (coding-system-for-read coding)
                   (set-auto-coding-function (and auto #'df-order-auto))
                   (file-coding-system-alist nil)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file nil beg end)))
                             (error (list 'error (mapcar (lambda (x) (if (equal x file) 'FILE x)) err))))))
              (list label result (eq (current-buffer) origin) (point)
                    (string-to-list (buffer-string)) enable-multibyte-characters
                    last-coding-system-used
                    (with-current-buffer origin (list (point) (string-to-list (buffer-string))))
                    (with-current-buffer other (list (point) (string-to-list (buffer-string))))
                    (file-exists-p file) (nreverse df-order-events)))))
      (when (file-exists-p file) (delete-file file))
      (when (file-exists-p (concat file ".old")) (delete-file (concat file ".old")))
      (kill-buffer other))))
(append
  (mapcar (lambda (coding) (df-order-case coding coding "ab" "cd" 'rewrite nil nil nil nil nil))
          '(utf-8-unix emacs-mule-unix raw-text-unix no-conversion utf-16le-unix shift_jis))
  (list
   (df-order-case 'grow 'utf-8-unix "ab" "cdef" 'rewrite nil nil nil nil nil)
   (df-order-case 'shrink 'utf-8-unix "abcd" "xy" 'rewrite nil nil nil nil nil)
   (df-order-case 'empty-grow 'utf-8-unix "" "cd" 'rewrite nil nil nil nil nil)
   (df-order-case 'slice 'utf-8-unix "abcd" "012345" 'rewrite 1 3 nil nil nil)
   (df-order-case 'end-beyond-old 'utf-8-unix "ab" "012345" 'rewrite 0 4 nil nil nil)
   (df-order-case 'zero-range 'utf-8-unix "ab" "cd" 'rewrite 0 0 nil nil nil)
   (df-order-case 'rename 'utf-8-unix "ab" "cd" 'rename nil nil nil nil nil)
   (df-order-case 'unlink 'utf-8-unix "ab" "cd" 'unlink nil nil nil nil nil))))"###,
        expect![[
            r###""OK ((utf-8-unix (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (emacs-mule-unix (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t emacs-mule-unix (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (raw-text-unix (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t raw-text-unix (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (no-conversion (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t no-conversion (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (utf-16le-unix (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t utf-16le-unix (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (shift_jis (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t shift_jis (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (grow (count 4) t 4 (80 82 69 99 100 101 102 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 99 100 101 102 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 8 0 4))) (shrink (count 2) t 4 (80 82 69 120 121 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 120 121 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (empty-grow (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (slice (count 2) t 4 (80 82 69 49 50 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 49 50 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (end-beyond-old (count 4) t 4 (80 82 69 48 49 50 51 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 48 49 50 51 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 8 0 4))) (zero-range (count 0) t 4 (80 82 69 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t nil) (rename (count 2) t 4 (80 82 69 97 98 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 97 98 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (unlink (count 2) t 4 (80 82 69 97 98 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 97 98 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) nil ((before 4 4 4) (after 4 6 0 4))))""###
        ]],
    );
}

#[test]
fn file_read_preparation_prepared_live_point_mode_and_buffer() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-order-file nil)
(defvar df-order-action nil)
(defvar df-order-new nil)
(defvar df-order-code nil)
(defvar df-order-events nil)
(defvar df-order-other nil)
(defun df-order-write (text file coding)
  (let ((coding-system-for-write 'no-conversion))
    (write-region (encode-coding-string text coding) nil file nil 'silent)))
(defun df-order-before (beg end)
  (push (list 'before beg end (point)) df-order-events)
  (cond
   ((eq df-order-action 'rewrite) (df-order-write df-order-new df-order-file df-order-code))
   ((eq df-order-action 'rename)
    (rename-file df-order-file (concat df-order-file ".old"))
    (df-order-write df-order-new df-order-file df-order-code))
   ((eq df-order-action 'unlink) (delete-file df-order-file))
   ((eq df-order-action 'point) (goto-char 2))
   ((eq df-order-action 'narrow) (narrow-to-region 2 8))
   ((eq df-order-action 'multi) (set-buffer-multibyte t))
   ((eq df-order-action 'unibyte) (set-buffer-multibyte nil))
   ((eq df-order-action 'switch) (set-buffer df-order-other))
   ((eq df-order-action 'coding) (setq coding-system-for-read 'no-conversion))
   ((eq df-order-action 'signal) (error "df-order-before"))))
(defun df-order-after (beg end old)
  (push (list 'after beg end old (point)) df-order-events))
(defun df-order-auto (_file n)
  (push (list 'auto n (string-to-list (buffer-string))) df-order-events)
  'utf-8-unix)
(defun df-order-case (label coding old new action beg end empty unibyte auto)
  (let ((file (make-temp-file "df-order-"))
        (other (generate-new-buffer " *df-order-other*")))
    (unwind-protect
        (progn
          (df-order-write old file (or coding 'utf-8-unix))
          (with-current-buffer other
            (insert "TARGET") (goto-char 3)
            (add-hook 'before-change-functions #'df-order-before nil t)
            (add-hook 'after-change-functions #'df-order-after nil t))
          (with-temp-buffer
            (when unibyte (set-buffer-multibyte nil))
            (unless empty (insert "PRE" "SUFFIX") (goto-char 4))
            (add-hook 'before-change-functions #'df-order-before nil t)
            (add-hook 'after-change-functions #'df-order-after nil t)
            (let* ((origin (current-buffer))
                   (df-order-file file)
                   (df-order-action action)
                   (df-order-code (or coding 'utf-8-unix))
                   (df-order-new new)
                   (df-order-other other)
                   (df-order-events nil)
                   (coding-system-for-read coding)
                   (set-auto-coding-function (and auto #'df-order-auto))
                   (file-coding-system-alist nil)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file nil beg end)))
                             (error (list 'error (mapcar (lambda (x) (if (equal x file) 'FILE x)) err))))))
              (list label result (eq (current-buffer) origin) (point)
                    (string-to-list (buffer-string)) enable-multibyte-characters
                    last-coding-system-used
                    (with-current-buffer origin (list (point) (string-to-list (buffer-string))))
                    (with-current-buffer other (list (point) (string-to-list (buffer-string))))
                    (file-exists-p file) (nreverse df-order-events)))))
      (when (file-exists-p file) (delete-file file))
      (when (file-exists-p (concat file ".old")) (delete-file (concat file ".old")))
      (kill-buffer other))))
(list
   (df-order-case 'point 'utf-8-unix "ab" "cd" 'point nil nil nil nil nil)
   (df-order-case 'mule-point 'emacs-mule-unix "ab" "cd" 'point nil nil nil nil nil)
   (df-order-case 'narrow 'utf-8-unix "ab" "cd" 'narrow nil nil nil nil nil)
   (df-order-case 'switch 'utf-8-unix "ab" "cd" 'switch nil nil nil nil nil)
   (df-order-case 'mule-switch 'emacs-mule-unix "ab" "cd" 'switch nil nil nil nil nil)
   (df-order-case 'multi 'utf-8-unix (string #xe9) "" 'multi nil nil nil t nil)
   (df-order-case 'unibyte 'utf-8-unix (string #xe9) "" 'unibyte nil nil nil nil nil)
   (df-order-case 'early-coding 'utf-8-unix (string #xe9) "" 'coding nil nil nil nil nil)
   (df-order-case 'late-coding 'utf-8-unix (string #xe9) "" 'coding nil nil t nil nil)))"###,
        expect![[
            r###""OK ((point (count 2) t 2 (80 97 98 82 69 83 85 70 70 73 88) t utf-8-unix (2 (80 97 98 82 69 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 2 4 0 2))) (mule-point (count 2) t 2 (80 97 98 82 69 83 85 70 70 73 88) t emacs-mule-unix (2 (80 97 98 82 69 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 2 4 0 2))) (narrow (count 2) t 4 (82 69 97 98 83 85 70 70) t utf-8-unix (4 (82 69 97 98 83 85 70 70)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (switch (count 2) nil 3 (84 65 97 98 82 71 69 84) t utf-8-unix (4 (80 82 69 83 85 70 70 73 88)) (3 (84 65 97 98 82 71 69 84)) t ((before 4 4 4) (after 3 5 0 3))) (mule-switch (count 2) nil 3 (84 65 97 98 82 71 69 84) t emacs-mule-unix (4 (80 82 69 83 85 70 70 73 88)) (3 (84 65 97 98 82 71 69 84)) t ((before 4 4 4) (after 3 5 0 3))) (multi (count 2) t 4 (80 82 69 4194243 4194217 83 85 70 70 73 88) t raw-text-unix (4 (80 82 69 4194243 4194217 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (unibyte (count 1) t 4 (80 82 69 195 169 83 85 70 70 73 88) nil utf-8-unix (4 (80 82 69 195 169 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 5 0 4))) (early-coding (count 1) t 4 (80 82 69 233 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 233 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 5 0 4))) (late-coding (count 2) t 1 (4194243 4194217) t no-conversion (1 (4194243 4194217)) (3 (84 65 82 71 69 84)) t ((before 1 1 1) (after 1 3 0 1))))""###
        ]],
    );
}

#[test]
fn file_read_preparation_coding_probe_before_or_after_preparation() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-order-file nil)
(defvar df-order-action nil)
(defvar df-order-new nil)
(defvar df-order-code nil)
(defvar df-order-events nil)
(defvar df-order-other nil)
(defun df-order-write (text file coding)
  (let ((coding-system-for-write 'no-conversion))
    (write-region (encode-coding-string text coding) nil file nil 'silent)))
(defun df-order-before (beg end)
  (push (list 'before beg end (point)) df-order-events)
  (cond
   ((eq df-order-action 'rewrite) (df-order-write df-order-new df-order-file df-order-code))
   ((eq df-order-action 'rename)
    (rename-file df-order-file (concat df-order-file ".old"))
    (df-order-write df-order-new df-order-file df-order-code))
   ((eq df-order-action 'unlink) (delete-file df-order-file))
   ((eq df-order-action 'point) (goto-char 2))
   ((eq df-order-action 'narrow) (narrow-to-region 2 8))
   ((eq df-order-action 'multi) (set-buffer-multibyte t))
   ((eq df-order-action 'unibyte) (set-buffer-multibyte nil))
   ((eq df-order-action 'switch) (set-buffer df-order-other))
   ((eq df-order-action 'coding) (setq coding-system-for-read 'no-conversion))
   ((eq df-order-action 'signal) (error "df-order-before"))))
(defun df-order-after (beg end old)
  (push (list 'after beg end old (point)) df-order-events))
(defun df-order-auto (_file n)
  (push (list 'auto n (string-to-list (buffer-string))) df-order-events)
  'utf-8-unix)
(defun df-order-case (label coding old new action beg end empty unibyte auto)
  (let ((file (make-temp-file "df-order-"))
        (other (generate-new-buffer " *df-order-other*")))
    (unwind-protect
        (progn
          (df-order-write old file (or coding 'utf-8-unix))
          (with-current-buffer other
            (insert "TARGET") (goto-char 3)
            (add-hook 'before-change-functions #'df-order-before nil t)
            (add-hook 'after-change-functions #'df-order-after nil t))
          (with-temp-buffer
            (when unibyte (set-buffer-multibyte nil))
            (unless empty (insert "PRE" "SUFFIX") (goto-char 4))
            (add-hook 'before-change-functions #'df-order-before nil t)
            (add-hook 'after-change-functions #'df-order-after nil t)
            (let* ((origin (current-buffer))
                   (df-order-file file)
                   (df-order-action action)
                   (df-order-code (or coding 'utf-8-unix))
                   (df-order-new new)
                   (df-order-other other)
                   (df-order-events nil)
                   (coding-system-for-read coding)
                   (set-auto-coding-function (and auto #'df-order-auto))
                   (file-coding-system-alist nil)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file nil beg end)))
                             (error (list 'error (mapcar (lambda (x) (if (equal x file) 'FILE x)) err))))))
              (list label result (eq (current-buffer) origin) (point)
                    (string-to-list (buffer-string)) enable-multibyte-characters
                    last-coding-system-used
                    (with-current-buffer origin (list (point) (string-to-list (buffer-string))))
                    (with-current-buffer other (list (point) (string-to-list (buffer-string))))
                    (file-exists-p file) (nreverse df-order-events)))))
      (when (file-exists-p file) (delete-file file))
      (when (file-exists-p (concat file ".old")) (delete-file (concat file ".old")))
      (kill-buffer other))))
(list
   (df-order-case 'nonempty-auto nil "ab" "cd" 'rewrite nil nil nil nil t)
   (df-order-case 'empty-auto nil "ab" "cd" 'rewrite nil nil t nil t)
   (df-order-case 'nonempty-auto-empty nil "" "cd" 'rewrite nil nil nil nil t)
   (df-order-case 'nonempty-auto-rename nil "ab" "cd" 'rename nil nil nil nil t)))"###,
        expect![[
            r###""OK ((nonempty-auto (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((auto 2 (97 98)) (before 4 4 4) (after 4 6 0 4))) (empty-auto (count 2) t 1 (99 100) t utf-8-unix (1 (99 100)) (3 (84 65 82 71 69 84)) t ((before 1 1 1) (auto 2 (99 100)) (after 1 3 0 1))) (nonempty-auto-empty (count 2) t 4 (80 82 69 99 100 83 85 70 70 73 88) t undecided (4 (80 82 69 99 100 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((before 4 4 4) (after 4 6 0 4))) (nonempty-auto-rename (count 2) t 4 (80 82 69 97 98 83 85 70 70 73 88) t utf-8-unix (4 (80 82 69 97 98 83 85 70 70 73 88)) (3 (84 65 82 71 69 84)) t ((auto 2 (97 98)) (before 4 4 4) (after 4 6 0 4))))""###
        ]],
    );
}

#[test]
fn file_read_preparation_preparation_precedes_postread_and_short_circuits_errors() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-event-log nil)
(defvar df-event-signal nil)
(defvar df-event-identity nil)
(defvar df-event-origin nil)
(defun df-event-before (beg end)
  (push (list 'before beg end) df-event-log)
  (when df-event-signal (error "df-event-before")))
(defun df-event-post (n)
  (push (if df-event-identity
            (list 'post n (eq (current-buffer) df-event-origin) (point)
                  (string-to-list (buffer-string)))
          (list 'post n)) df-event-log)
  n)
(defun df-event-after (beg end old)
  (push (list 'after beg end old) df-event-log))
(define-coding-system 'df-event-utf8 "File preparation event order"
  :coding-type 'utf-8 :charset-list '(unicode) :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-event-post)
(define-coding-system 'df-event-mule "Mule file preparation event order"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-event-post)
(define-coding-system 'df-event-raw "Raw file preparation event order"
  :coding-type 'raw-text :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-event-post)
(defun df-event-case (coding signal-before identity zero)
  (let ((file (make-temp-file "df-event-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region "ab" nil file nil 'silent))
          (with-temp-buffer
            (insert "PRE" "SUFFIX") (goto-char 4)
            (add-hook 'before-change-functions #'df-event-before nil t)
            (add-hook 'after-change-functions #'df-event-after nil t)
            (let* ((coding-system-for-read coding)
                   (set-auto-coding-function nil)
                   (file-coding-system-alist nil)
                   (df-event-log nil)
                   (df-event-origin (current-buffer))
                   (df-event-signal signal-before)
                   (df-event-identity identity)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file nil 0 (and zero 0))))
                             (error (list 'error err)))))
              (list coding signal-before identity zero result (point)
                    (string-to-list (buffer-string)) (nreverse df-event-log)))))
      (delete-file file))))
(list
 (df-event-case 'df-event-utf8 nil nil nil)
 (df-event-case 'df-event-mule nil nil nil)
 (df-event-case 'df-event-raw nil nil nil)
 (df-event-case 'df-event-utf8 t nil nil)
 (df-event-case 'df-event-mule t nil nil)
 (df-event-case 'df-event-utf8 nil nil t)))"###,
        expect![[
            r###""OK ((df-event-utf8 nil nil nil (count 2) 4 (80 82 69 97 98 83 85 70 70 73 88) ((before 4 4) (post 2) (after 4 6 0))) (df-event-mule nil nil nil (count 2) 4 (80 82 69 97 98 83 85 70 70 73 88) ((before 4 4) (post 2) (after 4 6 0))) (df-event-raw nil nil nil (count 2) 4 (80 82 69 97 98 83 85 70 70 73 88) ((before 4 4) (post 2) (after 4 6 0))) (df-event-utf8 t nil nil (error (error \"df-event-before\")) 4 (80 82 69 83 85 70 70 73 88) ((before 4 4))) (df-event-mule t nil nil (error (error \"df-event-before\")) 4 (80 82 69 83 85 70 70 73 88) ((before 4 4))) (df-event-utf8 nil nil t (count 0) 4 (80 82 69 83 85 70 70 73 88) nil))""###
        ]],
    );
}

#[test]
fn file_read_preparation_retains_early_setup_when_before_hook_adds_postread() {
    assert_oracle_parity_expect(
        r###"(progn
  (defvar df-early-setup-events nil)
  (defun df-early-setup-post (n)
    (push 'post df-early-setup-events)
    n)
  (defun df-early-setup-before (_beg _end)
    (push 'before df-early-setup-events)
    (coding-system-put 'df-early-setup-raw :post-read-conversion
                       'df-early-setup-post))
  (define-coding-system 'df-early-setup-raw "Early setup diagnostic"
    :coding-type 'raw-text :mnemonic ?R :eol-type 'unix)
  (let ((file (make-temp-file "df-early-setup-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region "a" nil file nil 'silent))
          (with-temp-buffer
            (set-buffer-multibyte nil)
            (insert "OLD")
            (goto-char 2)
            (add-hook 'before-change-functions 'df-early-setup-before nil t)
            (let ((coding-system-for-read 'df-early-setup-raw)
                  (set-auto-coding-function nil)
                  (file-coding-system-alist nil)
                  (df-early-setup-events nil))
              (let ((n (nth 1 (insert-file-contents file))))
                (list n (buffer-string) (point)
                      (nreverse df-early-setup-events))))))
      (delete-file file))))"###,
        expect![[r###""OK (1 \"OaLD\" 2 (before))""###]],
    );
}

#[test]
fn file_read_preparation_ccl_empty_flush_respects_numerical_budget_notifications() {
    assert_oracle_parity_expect(
        r###"(progn
  ;; Literal program reused unchanged from ccl_zero_charset_id_writes_character_identity.
  ;; Fresh coding decoders initialize r0=r1=0, so this writes one NUL and ends.
  (register-ccl-program 'df-zero-budget-ccl [1 3 16447 22])
  ;; Same 16-argument CCL coding definition shape as
  ;; ccl_coding_system_executes_registered_identity_program.
  (define-coding-system-internal
    'df-zero-budget-coding ?C 'ccl nil nil nil nil nil nil 63 nil nil
    'unix 'df-zero-budget-ccl 'df-zero-budget-ccl nil)
  (defvar df-zero-budget-events nil)
  (defun df-zero-budget-before (beg end)
    (push (list 'before beg end) df-zero-budget-events))
  (defun df-zero-budget-after (beg end old)
    (push (list 'after beg end old) df-zero-budget-events))
  (let ((file (make-temp-file "df-zero-budget-")))
    (unwind-protect
        (mapcar
         (lambda (zero)
           (with-temp-buffer
             (insert "PRE" "SUFFIX")
             (goto-char 4)
             (add-hook 'before-change-functions 'df-zero-budget-before nil t)
             (add-hook 'after-change-functions 'df-zero-budget-after nil t)
             (let ((coding-system-for-read 'df-zero-budget-coding)
                   (set-auto-coding-function nil)
                   (file-coding-system-alist nil)
                   (df-zero-budget-events nil))
               (let ((n (nth 1 (insert-file-contents file nil 0 (and zero 0)))))
                 (list (if zero 'zero 'eof) n
                       (string-to-list (buffer-string)) (point)
                       (nreverse df-zero-budget-events))))))
         '(t nil))
      (delete-file file))))"###,
        expect![[
            r###""OK ((zero 1 (80 82 69 0 83 85 70 70 73 88) 4 nil) (eof 1 (80 82 69 0 83 85 70 70 73 88) 4 ((before 4 4) (after 4 5 0))))""###
        ]],
    );
}

#[test]
fn file_read_preparation_ascii_gap_eol_shortcut_ignores_late_inhibit() {
    assert_oracle_parity_expect(
        r###"(progn
  (defvar df-eol-next nil)
  (defvar df-eol-events nil)
  (defun df-eol-before (_beg _end)
    (push 'before df-eol-events)
    (setq inhibit-eol-conversion df-eol-next))
  (defun df-eol-case (label text initial next)
    (let ((file (make-temp-file "df-eol-phase-")))
      (unwind-protect
          (progn
            (let ((coding-system-for-write 'no-conversion))
              (write-region (encode-coding-string text 'utf-8-unix)
                            nil file nil 'silent))
            (with-temp-buffer
              (insert "PRE" "SUFFIX")
              (goto-char 4)
              (add-hook 'before-change-functions 'df-eol-before nil t)
              (let ((coding-system-for-read 'utf-8-dos)
                    (set-auto-coding-function nil)
                    (file-coding-system-alist nil)
                    (inhibit-eol-conversion initial)
                    (df-eol-next next)
                    (df-eol-events nil))
                (let ((n (nth 1 (insert-file-contents file))))
                  (list label initial next n
                        (string-to-list (buffer-string)) (point)
                        inhibit-eol-conversion (nreverse df-eol-events))))))
        (delete-file file))))
  (list
   (df-eol-case 'ascii-enable-inhibit "a\r\n" nil t)
   (df-eol-case 'ascii-disable-inhibit "a\r\n" t nil)
   (df-eol-case 'unicode-enable-inhibit (concat (string #xe9) "\r\n") nil t)
   (df-eol-case 'unicode-disable-inhibit (concat (string #xe9) "\r\n") t nil)))"###,
        expect![[
            r###""OK ((ascii-enable-inhibit nil t 2 (80 82 69 97 10 83 85 70 70 73 88) 4 t (before)) (ascii-disable-inhibit t nil 2 (80 82 69 97 10 83 85 70 70 73 88) 4 nil (before)) (unicode-enable-inhibit nil t 3 (80 82 69 233 13 10 83 85 70 70 73 88) 4 t (before)) (unicode-disable-inhibit t nil 2 (80 82 69 233 10 83 85 70 70 73 88) 4 nil (before)))""###
        ]],
    );
}

#[test]
fn file_read_preparation_raw_ascii_shortcut_uses_live_translation_table_presence() {
    assert_oracle_parity_expect(
        r###"(progn
  (define-coding-system 'df-raw-listnil-dos "Raw nil-list shortcut control"
    :coding-type 'raw-text :mnemonic ?R :eol-type 'dos)
  (coding-system-put 'df-raw-listnil-dos :decode-translation-table (list nil))
  (defun df-raw-table-case (label coding enabled standard)
    (let ((file (make-temp-file "df-raw-table-")))
      (unwind-protect
          (progn
            (let ((coding-system-for-write 'no-conversion))
              (write-region "a\r\n" nil file nil 'silent))
            (with-temp-buffer
              (insert "PRE" "SUFFIX")
              (goto-char 4)
              (let ((coding-system-for-read coding)
                    (set-auto-coding-function nil)
                    (file-coding-system-alist nil)
                    (inhibit-eol-conversion t)
                    (disable-ascii-optimization nil)
                    (enable-character-translation enabled)
                    (standard-translation-table-for-decode standard))
                (let ((n (nth 1 (insert-file-contents file))))
                  (list label enabled n (string-to-list (buffer-string))
                        (point))))))
        (delete-file file))))
  (list
   (df-raw-table-case 'standard 'raw-text-dos t (make-char-table nil nil))
   (df-raw-table-case 'standard 'raw-text-dos nil (make-char-table nil nil))
   (df-raw-table-case 'listnil 'df-raw-listnil-dos t nil)
   (df-raw-table-case 'listnil 'df-raw-listnil-dos nil nil)))"###,
        expect![[
            r###""OK ((standard t 3 (80 82 69 97 13 10 83 85 70 70 73 88) 4) (standard nil 2 (80 82 69 97 10 83 85 70 70 73 88) 4) (listnil t 3 (80 82 69 97 13 10 83 85 70 70 73 88) 4) (listnil nil 2 (80 82 69 97 10 83 85 70 70 73 88) 4))""###
        ]],
    );
}
