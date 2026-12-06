use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn emacs_mule_translation_r3_replace_no_insert_keeps_live_point() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-r3-events nil)
(defvar df-r3-return nil)
(defun df-r3-set-coding (n visit)
  (push (list 'coding n visit (point) (point-min) (point-max)) df-r3-events)
  df-r3-return)
(defun df-r3-noinsert-case (label old new pt visit answer narrow)
  (let ((file (make-temp-file "df-r3-noinsert-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region new nil file nil 'silent))
          (with-temp-buffer
            (insert old)
            (when narrow (narrow-to-region (car narrow) (cadr narrow)))
            (goto-char pt)
            (let* ((coding-system-for-read 'utf-8-unix)
                   (df-r3-return answer)
                   (df-r3-events nil)
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file visit nil nil t)))
                             (error (list 'error err)))))
              (list label result (point) (string-to-list (buffer-string))
                    (nreverse df-r3-events)))))
      (delete-file file))))
(let ((saved-coding (symbol-function 'after-insert-file-set-coding))
      (saved-format (symbol-function 'format-decode)))
  (unwind-protect
      (progn
        (fset 'after-insert-file-set-coding #'df-r3-set-coding)
        (fmakunbound 'format-decode)
        (let ((multi (concat "h" (string #xe9) "llo w" (string #xf6) "rld")))
          (list
           (df-r3-noinsert-case 'identical "abcdef" "abcdef" 1 nil 1 nil)
           (df-r3-noinsert-case 'identical-middle "abcdef" "abcdef" 4 nil 1 nil)
           (df-r3-noinsert-case 'truncate "abcXYZ" "abc" 2 nil 1 nil)
           (df-r3-noinsert-case 'visit-multibyte (concat multi " EXTRA") multi 3 t 2 nil)
           (df-r3-noinsert-case 'identical-nil "abcdef" "abcdef" 1 nil nil nil)
           (df-r3-noinsert-case 'narrowed "xxabcdefyy" "abcdef" 4 nil 1 '(3 9))
           (df-r3-noinsert-case 'middle-delete "abcXYZdef" "abcdef" 2 nil 1 nil)
           (df-r3-noinsert-case 'empty "abc" "" 2 nil 0 nil))))
    (fset 'after-insert-file-set-coding saved-coding)
    (fset 'format-decode saved-format))))"###,
        expect![[
            r###""OK ((identical (count 1) 1 (97 98 99 100 101 102) ((coding 0 nil 1 1 7))) (identical-middle (count 1) 4 (97 98 99 100 101 102) ((coding 0 nil 4 1 7))) (truncate (count 1) 2 (97 98 99) ((coding 0 nil 2 1 4))) (visit-multibyte (count 2) 3 (104 233 108 108 111 32 119 246 114 108 100) ((coding 0 t 3 1 12))) (identical-nil (count 0) 1 (97 98 99 100 101 102) ((coding 0 nil 1 1 7))) (narrowed (count 1) 4 (97 98 99 100 101 102) ((coding 0 nil 4 3 9))) (middle-delete (count 1) 2 (97 98 99 100 101 102) ((coding 0 nil 4 1 7))) (empty (count 0) 1 nil ((coding 0 nil 1 1 1))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_r3_replace_callback_full_accessible_extent() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-r3-events nil)
(defvar df-r3-mode nil)
(defun df-r3-format (_fmt n visit)
  (push (list 'fd n (point) (point-min) (point-max)) df-r3-events)
  (cond
   ((eq df-r3-mode 'fd-small) 1)
   ((eq df-r3-mode 'fd-property)
    (put-text-property (point-min) (1+ (point-min)) 'df-r3 t) 1)
   ((eq df-r3-mode 'fd-modify)
    (delete-region (point-min) (1+ (point-min)))
    (goto-char (point-min)) 2)
   ((eq df-r3-mode 'fd-move) (goto-char (+ (point-min) 2)) n)
   ((eq df-r3-mode 'fd-zero) 0)
   ((eq df-r3-mode 'fd-nil) nil)
   (t n)))
(defun df-r3-hook-one (n)
  (push (list 'h1 n (point) (point-min) (point-max)) df-r3-events)
  (cond
   ((eq df-r3-mode 'hook-small) 1)
   ((eq df-r3-mode 'hook-property)
    (put-text-property (point-min) (1+ (point-min)) 'df-r3 t) 1)
   ((eq df-r3-mode 'hook-modify)
    (delete-region (point-min) (1+ (point-min)))
    (goto-char (point-min)) 2)
   ((eq df-r3-mode 'hook-nil-move) (goto-char (+ (point-min) 2)) nil)
   ((eq df-r3-mode 'fd-move) (goto-char (+ (point-min) 3)) 1)
   ((eq df-r3-mode 'fd-zero) 0)
   (t nil)))
(defun df-r3-hook-two (n)
  (push (list 'h2 n (point) (point-min) (point-max)) df-r3-events)
  nil)
(defun df-r3-pipeline-case (mode replace visit narrow)
  (let ((file (make-temp-file "df-r3-pipeline-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region "aaaaDDDcccc" nil file nil 'silent))
          (with-temp-buffer
            (if narrow (insert "xxaaaaBBccccyy") (insert "aaaaBBcccc"))
            (when narrow (narrow-to-region 3 13))
            (goto-char (1+ (point-min)))
            (let* ((coding-system-for-read 'utf-8-unix)
                   (df-r3-mode mode)
                   (df-r3-events nil)
                   (after-insert-file-functions '(df-r3-hook-one df-r3-hook-two))
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file visit nil nil replace)))
                             (error (list 'error err)))))
              (list mode replace visit narrow result (point)
                    (string-to-list (buffer-string))
                    (get-text-property (point-min) 'df-r3)
                    (nreverse df-r3-events)))))
      (delete-file file))))
(let ((saved-coding (symbol-function 'after-insert-file-set-coding))
      (saved-format (symbol-function 'format-decode)))
  (unwind-protect
      (progn
        (fset 'after-insert-file-set-coding (lambda (_n _visit) nil))
        (fset 'format-decode #'df-r3-format)
        (list (df-r3-pipeline-case 'identity t nil nil) (df-r3-pipeline-case 'identity t nil t) (df-r3-pipeline-case 'identity t t nil) (df-r3-pipeline-case 'fd-move t nil nil) (df-r3-pipeline-case 'hook-nil-move t nil nil)))
    (fset 'after-insert-file-set-coding saved-coding)
    (fset 'format-decode saved-format))))"###,
        expect![[
            r###""OK ((identity t nil nil (count 3) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12) (h1 11 1 1 12) (h2 11 1 1 12))) (identity t nil t (count 3) 4 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 3 3 14) (h1 11 3 3 14) (h2 11 3 3 14))) (identity t t nil (count 3) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12) (h1 11 1 1 12) (h2 11 1 1 12))) (fd-move t nil nil (error (wrong-type-argument inserted-chars 11)) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12))) (hook-nil-move t nil nil (count 3) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12) (h1 11 1 1 12) (h2 11 1 1 12))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_r3_replace_callback_result_requires_character_change() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-r3-events nil)
(defvar df-r3-mode nil)
(defun df-r3-format (_fmt n visit)
  (push (list 'fd n (point) (point-min) (point-max)) df-r3-events)
  (cond
   ((eq df-r3-mode 'fd-small) 1)
   ((eq df-r3-mode 'fd-property)
    (put-text-property (point-min) (1+ (point-min)) 'df-r3 t) 1)
   ((eq df-r3-mode 'fd-modify)
    (delete-region (point-min) (1+ (point-min)))
    (goto-char (point-min)) 2)
   ((eq df-r3-mode 'fd-move) (goto-char (+ (point-min) 2)) n)
   ((eq df-r3-mode 'fd-zero) 0)
   ((eq df-r3-mode 'fd-nil) nil)
   (t n)))
(defun df-r3-hook-one (n)
  (push (list 'h1 n (point) (point-min) (point-max)) df-r3-events)
  (cond
   ((eq df-r3-mode 'hook-small) 1)
   ((eq df-r3-mode 'hook-property)
    (put-text-property (point-min) (1+ (point-min)) 'df-r3 t) 1)
   ((eq df-r3-mode 'hook-modify)
    (delete-region (point-min) (1+ (point-min)))
    (goto-char (point-min)) 2)
   ((eq df-r3-mode 'hook-nil-move) (goto-char (+ (point-min) 2)) nil)
   ((eq df-r3-mode 'fd-move) (goto-char (+ (point-min) 3)) 1)
   ((eq df-r3-mode 'fd-zero) 0)
   (t nil)))
(defun df-r3-hook-two (n)
  (push (list 'h2 n (point) (point-min) (point-max)) df-r3-events)
  nil)
(defun df-r3-pipeline-case (mode replace visit narrow)
  (let ((file (make-temp-file "df-r3-pipeline-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region "aaaaDDDcccc" nil file nil 'silent))
          (with-temp-buffer
            (if narrow (insert "xxaaaaBBccccyy") (insert "aaaaBBcccc"))
            (when narrow (narrow-to-region 3 13))
            (goto-char (1+ (point-min)))
            (let* ((coding-system-for-read 'utf-8-unix)
                   (df-r3-mode mode)
                   (df-r3-events nil)
                   (after-insert-file-functions '(df-r3-hook-one df-r3-hook-two))
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file visit nil nil replace)))
                             (error (list 'error err)))))
              (list mode replace visit narrow result (point)
                    (string-to-list (buffer-string))
                    (get-text-property (point-min) 'df-r3)
                    (nreverse df-r3-events)))))
      (delete-file file))))
(let ((saved-coding (symbol-function 'after-insert-file-set-coding))
      (saved-format (symbol-function 'format-decode)))
  (unwind-protect
      (progn
        (fset 'after-insert-file-set-coding (lambda (_n _visit) nil))
        (fset 'format-decode #'df-r3-format)
        (mapcar (lambda (mode) (df-r3-pipeline-case mode t nil nil)) '(fd-small fd-property fd-modify hook-small hook-property hook-modify fd-zero)))
    (fset 'after-insert-file-set-coding saved-coding)
    (fset 'format-decode saved-format))))"###,
        expect![[
            r###""OK ((fd-small t nil nil (count 3) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12) (h1 11 1 1 12) (h2 11 1 1 12))) (fd-property t nil nil (count 3) 2 (97 97 97 97 68 68 68 99 99 99 99) t ((fd 11 1 1 12) (h1 11 1 1 12) (h2 11 1 1 12))) (fd-modify t nil nil (count 2) 1 (97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12) (h1 10 1 1 11) (h2 10 1 1 11))) (hook-small t nil nil (count 3) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12) (h1 11 1 1 12) (h2 11 1 1 12))) (hook-property t nil nil (count 3) 2 (97 97 97 97 68 68 68 99 99 99 99) t ((fd 11 1 1 12) (h1 11 1 1 12) (h2 11 1 1 12))) (hook-modify t nil nil (count 2) 1 (97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12) (h1 11 1 1 12) (h2 10 1 1 11))) (fd-zero t nil nil (count 3) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12) (h1 11 1 1 12) (h2 11 1 1 12))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_r3_format_nil_is_invalid_on_insert_and_replace() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-r3-events nil)
(defvar df-r3-mode nil)
(defun df-r3-format (_fmt n visit)
  (push (list 'fd n (point) (point-min) (point-max)) df-r3-events)
  (cond
   ((eq df-r3-mode 'fd-small) 1)
   ((eq df-r3-mode 'fd-property)
    (put-text-property (point-min) (1+ (point-min)) 'df-r3 t) 1)
   ((eq df-r3-mode 'fd-modify)
    (delete-region (point-min) (1+ (point-min)))
    (goto-char (point-min)) 2)
   ((eq df-r3-mode 'fd-move) (goto-char (+ (point-min) 2)) n)
   ((eq df-r3-mode 'fd-zero) 0)
   ((eq df-r3-mode 'fd-nil) nil)
   (t n)))
(defun df-r3-hook-one (n)
  (push (list 'h1 n (point) (point-min) (point-max)) df-r3-events)
  (cond
   ((eq df-r3-mode 'hook-small) 1)
   ((eq df-r3-mode 'hook-property)
    (put-text-property (point-min) (1+ (point-min)) 'df-r3 t) 1)
   ((eq df-r3-mode 'hook-modify)
    (delete-region (point-min) (1+ (point-min)))
    (goto-char (point-min)) 2)
   ((eq df-r3-mode 'hook-nil-move) (goto-char (+ (point-min) 2)) nil)
   ((eq df-r3-mode 'fd-move) (goto-char (+ (point-min) 3)) 1)
   ((eq df-r3-mode 'fd-zero) 0)
   (t nil)))
(defun df-r3-hook-two (n)
  (push (list 'h2 n (point) (point-min) (point-max)) df-r3-events)
  nil)
(defun df-r3-pipeline-case (mode replace visit narrow)
  (let ((file (make-temp-file "df-r3-pipeline-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region "aaaaDDDcccc" nil file nil 'silent))
          (with-temp-buffer
            (if narrow (insert "xxaaaaBBccccyy") (insert "aaaaBBcccc"))
            (when narrow (narrow-to-region 3 13))
            (goto-char (1+ (point-min)))
            (let* ((coding-system-for-read 'utf-8-unix)
                   (df-r3-mode mode)
                   (df-r3-events nil)
                   (after-insert-file-functions '(df-r3-hook-one df-r3-hook-two))
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file visit nil nil replace)))
                             (error (list 'error err)))))
              (list mode replace visit narrow result (point)
                    (string-to-list (buffer-string))
                    (get-text-property (point-min) 'df-r3)
                    (nreverse df-r3-events)))))
      (delete-file file))))
(let ((saved-coding (symbol-function 'after-insert-file-set-coding))
      (saved-format (symbol-function 'format-decode)))
  (unwind-protect
      (progn
        (fset 'after-insert-file-set-coding (lambda (_n _visit) nil))
        (fset 'format-decode #'df-r3-format)
        (list (df-r3-pipeline-case 'fd-nil nil nil nil) (df-r3-pipeline-case 'fd-nil t nil nil) (df-r3-pipeline-case 'fd-nil t t nil)))
    (fset 'after-insert-file-set-coding saved-coding)
    (fset 'format-decode saved-format))))"###,
        expect![[
            r###""OK ((fd-nil nil nil nil (error (wrong-type-argument inserted-chars nil)) 2 (97 97 97 97 97 68 68 68 99 99 99 99 97 97 97 66 66 99 99 99 99) nil ((fd 11 2 1 22))) (fd-nil t nil nil (error (wrong-type-argument inserted-chars nil)) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12))) (fd-nil t t nil (error (wrong-type-argument inserted-chars nil)) 2 (97 97 97 97 68 68 68 99 99 99 99) nil ((fd 11 1 1 12))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_r3_prefix_deletion_preserves_hook_point_and_unwinds_marker() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-r3-hmode nil)
(defvar df-r3-hevents nil)
(defun df-r3-deletion-hook (_beg _end _old)
  (push (list 'after (point)) df-r3-hevents)
  (cond
   ((eq df-r3-hmode 'move) (goto-char 3))
   ((eq df-r3-hmode 'insert) (goto-char 2) (insert "Q"))
   ((eq df-r3-hmode 'signal) (goto-char 3) (error "r3-delete-hook"))))
(defun df-r3-deletion-case (file mode)
  (with-temp-buffer
    (insert "abcXYZ") (goto-char 2)
    (let* ((coding-system-for-read 'utf-8-unix)
           (after-change-functions '(df-r3-deletion-hook))
           (df-r3-hmode mode)
           (df-r3-hevents nil)
           (result (condition-case err
                       (list 'count (nth 1 (insert-file-contents file nil nil nil t)))
                     (error (list 'error err)))))
      (list mode result (point) (string-to-list (buffer-string))
            (nreverse df-r3-hevents)))))
(let ((file (make-temp-file "df-r3-delete-hooks-"))
      (saved (symbol-function 'after-insert-file-set-coding)))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'utf-8-unix))
          (write-region "abc" nil file nil 'silent))
        (fset 'after-insert-file-set-coding
              (lambda (_n _visit)
                (push (list 'coding (point)) df-r3-hevents) nil))
        (mapcar (lambda (mode) (df-r3-deletion-case file mode))
                '(move insert signal)))
    (fset 'after-insert-file-set-coding saved)
    (delete-file file))))"###,
        expect![[
            r###""OK ((move (count 0) 2 (97 98 99) ((after 2) (coding 3))) (insert (count 0) 2 (97 81 98 99) ((after 2) (coding 3))) (signal (error (error \"r3-delete-hook\")) 2 (97 98 99) ((after 2))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_r3_replace_callback_selected_buffer_remains_current() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-r3-other nil)
(defvar df-r3-switch-at nil)
(defvar df-r3-sevents nil)
(defun df-r3-sformat (_fmt n _visit)
  (push (list 'fd n (point)) df-r3-sevents)
  (when (eq df-r3-switch-at 'format) (set-buffer df-r3-other))
  1)
(defun df-r3-shook (n)
  (push (list 'h n (point)) df-r3-sevents)
  (when (eq df-r3-switch-at 'hook) (set-buffer df-r3-other))
  1)
(defun df-r3-switch-case (file at)
  (let ((origin (generate-new-buffer " *r3-origin*"))
        (other (generate-new-buffer " *r3-other*")))
    (unwind-protect
        (progn
          (with-current-buffer other (insert "0123456789abcdef") (goto-char 4))
          (with-current-buffer origin
            (insert "aaaaBBcccc") (goto-char 2)
            (let* ((coding-system-for-read 'utf-8-unix)
                   (df-r3-other other)
                   (df-r3-switch-at at)
                   (df-r3-sevents nil)
                   (after-insert-file-functions '(df-r3-shook))
                   (result (condition-case err
                               (list 'count (nth 1 (insert-file-contents file nil nil nil t)))
                             (error (list 'error err)))))
              (list at result (eq (current-buffer) other) (point)
                    (with-current-buffer origin (point))
                    (nreverse df-r3-sevents)))))
      (kill-buffer origin) (kill-buffer other))))
(let ((file (make-temp-file "df-r3-switch-"))
      (saved-coding (symbol-function 'after-insert-file-set-coding))
      (saved-format (symbol-function 'format-decode)))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'utf-8-unix))
          (write-region "aaaaDDDcccc" nil file nil 'silent))
        (fset 'after-insert-file-set-coding (lambda (_n _visit) nil))
        (fset 'format-decode #'df-r3-sformat)
        (list (df-r3-switch-case file 'format) (df-r3-switch-case file 'hook)))
    (fset 'after-insert-file-set-coding saved-coding)
    (fset 'format-decode saved-format)
    (delete-file file))))"###,
        expect![[
            r###""OK ((format (count 1) t 2 1 ((fd 11 1) (h 16 1))) (hook (count 1) t 2 1 ((fd 11 1) (h 11 1))))""###
        ]],
    );
}
