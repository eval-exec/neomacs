//! Review regression: pinned GNU31.1 at a360712c9d; exact forms and outputs
//! attested in review-b1/b2 direct-pair artifacts before this test commit.
use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn file_read_empty_restores_entry_deactivate_mark() {
    assert_oracle_parity_expect(
        r#####"(progn
(defvar df-empty-before-count 0)
(defun df-empty-before (&rest _args)
  (setq df-empty-before-count (1+ df-empty-before-count)))
(defun df-empty-mark-case (label payload end initial)
  (let ((file (make-temp-file "df-empty-mark-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region payload nil file nil 'silent))
          (with-temp-buffer
            (insert "OLD") (goto-char 2)
            (setq deactivate-mark initial)
            (add-hook 'before-change-functions #'df-empty-before nil t)
            (let* ((df-empty-before-count 0)
                   (coding-system-for-read 'utf-8-unix)
                   (format-alist nil)
                   (after-insert-file-functions nil)
                   (result (insert-file-contents file nil 0 end)))
              (list label (nth 1 result) df-empty-before-count
                    deactivate-mark (buffer-string) (point)))))
      (delete-file file))))
(list (df-empty-mark-case 'eof "" nil nil)
      (df-empty-mark-case 'bounded-eof "" 1 nil)
      (df-empty-mark-case 'zero-budget "x" 0 nil)
      (df-empty-mark-case 'nonempty "x" 1 nil)
      (df-empty-mark-case 'restore-nonnil "" 1 'entry-mark)))"#####,
        expect![[
            r#####""OK ((eof 0 1 nil \"OLD\" 2) (bounded-eof 0 1 nil \"OLD\" 2) (zero-budget 0 0 nil \"OLD\" 2) (nonempty 1 1 t \"OxLD\" 2) (restore-nonnil 0 1 entry-mark \"OLD\" 2))""#####
        ]],
    );
}

#[test]
fn file_read_empty_unlocks_clean_visiting_buffer() {
    assert_oracle_parity_expect(
        r#####"(progn
(defvar df-empty-lock-events nil)
(defvar df-empty-lock-visited nil)
(defvar df-empty-lock-path nil)
(defun df-empty-lock-state ()
  (list (file-locked-p df-empty-lock-visited)
        (and (file-symlink-p df-empty-lock-path) t)
        (and (file-attributes df-empty-lock-path) t)))
(defun df-empty-lock-before (&rest _args)
  (push (df-empty-lock-state) df-empty-lock-events))
(defun df-empty-lock-case (label payload end)
  (let* ((visited (make-temp-file "df-empty-visited-"))
         (input (make-temp-file "df-empty-input-"))
         (create-lockfiles t)
         (lock-file-name-transforms nil)
         (lock (make-lock-file-name visited)))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region payload nil input nil 'silent))
          (with-temp-buffer
            (insert "OLD") (goto-char 2)
            (setq buffer-file-name visited
                  buffer-file-truename (file-truename visited))
            (set-buffer-modified-p nil)
            (setq deactivate-mark nil)
            (add-hook 'before-change-functions #'df-empty-lock-before nil t)
            (let* ((df-empty-lock-events nil)
                   (df-empty-lock-visited visited)
                   (df-empty-lock-path lock)
                   (coding-system-for-read 'utf-8-unix)
                   (format-alist nil)
                   (after-insert-file-functions nil)
                   (before (df-empty-lock-state))
                   (result (insert-file-contents input nil 0 end))
                   (after (df-empty-lock-state)))
              (list label (nth 1 result) before
                    (nreverse df-empty-lock-events) after
                    deactivate-mark (buffer-modified-p) (buffer-string)))))
      (ignore-errors (unlock-file visited))
      (when (or (file-symlink-p lock) (file-exists-p lock))
        (delete-file lock))
      (delete-file input)
      (delete-file visited))))
(list (df-empty-lock-case 'eof "" 1)
      (df-empty-lock-case 'zero-budget "x" 0)
      (df-empty-lock-case 'nonempty "x" 1)))"#####,
        expect![[
            r#####""OK ((eof 0 (nil nil nil) ((t t t)) (nil nil nil) nil nil \"OLD\") (zero-budget 0 (nil nil nil) nil (nil nil nil) nil nil \"OLD\") (nonempty 1 (nil nil nil) ((t t t)) (t t t) t t \"OxLD\"))""#####
        ]],
    );
}

#[cfg(target_os = "linux")]
#[test]
fn file_read_error_zero_bytes_rolls_back_preparation() {
    assert_oracle_parity_expect(
        r#####"(progn
(defvar df-empty-error-events nil)
(defvar df-empty-error-visited nil)
(defvar df-empty-error-lock nil)
(defun df-empty-error-lock-state ()
  (list (file-locked-p df-empty-error-visited)
        (and (file-symlink-p df-empty-error-lock) t)
        (and (file-attributes df-empty-error-lock) t)))
(defun df-empty-error-before (&rest _args)
  (push (df-empty-error-lock-state) df-empty-error-events))
(if (not (and (eq system-type 'gnu/linux)
              (file-readable-p "/proc/self/mem")))
    '(UNSUPPORTED requires-linux-proc-self-mem)
  (let* ((visited (make-temp-file "df-empty-error-visited-"))
         (create-lockfiles t)
         (lock-file-name-transforms nil)
         (lock (make-lock-file-name visited)))
    (unwind-protect
        (with-temp-buffer
          (insert "OLD") (goto-char 2)
          (setq buffer-file-name visited
                buffer-file-truename (file-truename visited))
          (set-buffer-modified-p nil)
          (setq deactivate-mark nil)
          (add-hook 'before-change-functions #'df-empty-error-before nil t)
          (let* ((df-empty-error-events nil)
                 (df-empty-error-visited visited)
                 (df-empty-error-lock lock)
                 (coding-system-for-read 'utf-8-unix)
                 (format-alist nil)
                 (after-insert-file-functions nil)
                 (before (df-empty-error-lock-state))
                 (result
                  (condition-case err
                      (list 'unexpected-success
                            (nth 1 (insert-file-contents "/proc/self/mem" nil 0 1)))
                    (file-error
                     (list 'file-error (equal (nth 1 err) "Read error")))
                    (error (list 'unexpected-error (car err))))))
            (list result before (nreverse df-empty-error-events)
                  (df-empty-error-lock-state) deactivate-mark
                  (buffer-modified-p) (buffer-string) (point))))
      (ignore-errors (unlock-file visited))
      (when (or (file-symlink-p lock) (file-exists-p lock))
        (delete-file lock))
      (delete-file visited)))))"#####,
        expect![[
            r#####""OK ((file-error t) (nil nil nil) ((t t t)) (nil nil nil) nil nil \"OLD\" 2)""#####
        ]],
    );
}

#[test]
fn file_read_empty_unlock_handler_preserves_mark_binding_locality() {
    assert_oracle_parity_expect(
        r#####"(progn
(defvar df-unlock-other nil)
(defvar df-unlock-events nil)
(defun df-unlock-mark-state ()
  (list deactivate-mark (local-variable-p 'deactivate-mark)
        (default-value 'deactivate-mark)))
(defun df-unlock-handler (operation &rest args)
  (let ((inhibit-file-name-handlers
         (cons #'df-unlock-handler
               (and (eq inhibit-file-name-operation operation)
                    inhibit-file-name-handlers)))
        (inhibit-file-name-operation operation))
    (prog1 (apply operation args)
      (when (eq operation 'unlock-file)
        (set-buffer df-unlock-other)
        (push (list 'unlock-selected-other (df-unlock-mark-state))
              df-unlock-events)))))
(let* ((visited (make-temp-file "df-unlock-visited-"))
       (input (make-temp-file "df-unlock-input-"))
       (origin (generate-new-buffer " *df-unlock-origin*"))
       (other (generate-new-buffer " *df-unlock-other*"))
       (entry-default (default-value 'deactivate-mark))
       (create-lockfiles t)
       (lock-file-name-transforms nil)
       (lock (make-lock-file-name visited)))
  (unwind-protect
      (progn
        (set-default 'deactivate-mark t)
        (with-current-buffer other
          (insert "TARGET") (goto-char 3)
          (kill-local-variable 'deactivate-mark))
        (with-current-buffer origin
          (insert "OLD") (goto-char 2)
          (setq buffer-file-name visited
                buffer-file-truename (file-truename visited))
          (set-buffer-modified-p nil)
          (setq deactivate-mark nil)
          (let* ((df-unlock-other other)
                 (df-unlock-events nil)
                 (coding-system-for-read 'utf-8-unix)
                 (format-alist nil)
                 (after-insert-file-functions nil)
                 (file-name-handler-alist
                  (cons (cons (concat "\\`" (regexp-quote visited) "\\'")
                              #'df-unlock-handler)
                        file-name-handler-alist))
                 (before-origin (df-unlock-mark-state))
                 (before-other
                  (with-current-buffer other (df-unlock-mark-state)))
                 (result (insert-file-contents input nil 0 1)))
            (list (nth 1 result) (eq (current-buffer) other)
                  before-origin before-other
                  (nreverse df-unlock-events)
                  (df-unlock-mark-state)
                  (with-current-buffer origin (df-unlock-mark-state))
                  (file-locked-p visited)
                  (and (or (file-symlink-p lock) (file-exists-p lock)) t)))))
    (ignore-errors (unlock-file visited))
    (when (or (file-symlink-p lock) (file-exists-p lock))
      (delete-file lock))
    (when (buffer-live-p origin) (kill-buffer origin))
    (when (buffer-live-p other) (kill-buffer other))
    (set-default 'deactivate-mark entry-default)
    (delete-file input)
    (delete-file visited))))"#####,
        expect![[
            r#####""OK (0 t (nil t t) (t nil t) ((unlock-selected-other (t nil t))) (nil nil nil) (t t nil) nil nil)""#####
        ]],
    );
}
