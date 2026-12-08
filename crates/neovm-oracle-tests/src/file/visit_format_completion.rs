//! VISIT completion precedes the existing format-return validator.
//! The invalid enriched stub must still signal and retain its text/format/point;
//! filename publication is already visible then. The valid stub is the control.
//! Expectations use checked GNU Emacs 31.1 at pinned source
//! a360712c9d272d950d8d8255ef74570f7e90b7d9.
//! oracle profile: linux-gtk3
//! oracle features: CAIRO DBUS FREETYPE GIF GLIB GMP GNUTLS GSETTINGS HARFBUZZ JPEG LCMS2 LIBXML2 MODULES NOTIFY INOTIFY PDUMPER PNG RSVG SECCOMP THREADS TIFF TOOLKIT_SCROLL_BARS TREE_SITTER WEBP X11 XDBE XIM XINERAMA XINPUT2 XPM XRANDR GTK3 ZLIB
//!
//! Run against a fresh candidate and the checked oracle:
//! `NEOVM_ORACLE_MODE=verify NEOVM_FORCE_ORACLE_PATH="$oracle"`
//! `NEOVM_BINARY_PATH="$candidate/runtime/neomacs"`
//! `NEOMACS_RUNTIME_ROOT="$candidate/runtime-root"`
//! `cargo nextest run --locked --cargo-profile release-fast -p neovm-oracle-tests`
//! `--lib -E 'test(file::visit_format_completion::)' --no-tests fail`
//! `--retries 0 --no-fail-fast --test-threads 1`.
//! The command is required verification; this header does not claim a Rust run.
use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn visit_completion_publishes_filename_before_invalid_format_result() {
    assert_oracle_parity_expect(
        r###"(progn
(defun df-enriched-stub-case (file valid)
  (with-temp-buffer
    (let ((enriched-mode nil))
      (if valid
          (defalias 'format-decode
            (lambda (_format len _visit)
              (delete-region (point-min) (point-max))
              (insert "hello\n")
              (setq buffer-file-format '(text/enriched))
              (goto-char (point-min))
              6))
        (defalias 'format-decode
          (lambda (_format len _visit)
            (delete-region (point-min) (point-max))
            (insert "hello\n")
            (setq buffer-file-format '(text/enriched))
            6)))
      (setq after-insert-file-functions
            (list (lambda (len)
                    (setq enriched-mode t)
                    len)))
      (let ((result (condition-case err
                        (list 'count (nth 1 (insert-file-contents file t)))
                      (error (list 'error err)))))
        (list valid result (string-to-list (buffer-string))
              buffer-file-format enriched-mode (point)
              (and buffer-file-name t))))))
(let ((file (make-temp-file "df-enriched-stub-" nil ".enriched"))
      (saved-format (symbol-function 'format-decode))
      (saved-after after-insert-file-functions))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region
           "Content-Type: text/enriched\n\n<x-color><param>orange red</param>hello</x-color>\n"
           nil file nil 'silent))
        (list (df-enriched-stub-case file nil)
              (df-enriched-stub-case file t)))
    (fset 'format-decode saved-format)
    (setq after-insert-file-functions saved-after)
    (delete-file file))))"###,
        expect![[
            r###""OK ((nil (error (wrong-type-argument inserted-chars 6)) (104 101 108 108 111 10) (text/enriched) nil 7 t) (t (count 6) (104 101 108 108 111 10) (text/enriched) t 1 t))""###
        ]],
    );
}

#[test]
fn visit_completion_state_precedes_format() {
    assert_oracle_parity_expect(
        r#####"(progn
(defvar df-vc-file nil)
(defvar df-vc-valid nil)
(defvar df-vc-events nil)
(defun df-vc-state ()
  (list (equal buffer-file-name df-vc-file)
        (buffer-modified-p)
        (cond ((eq buffer-undo-list t) 'disabled)
              ((null buffer-undo-list) 'empty) (t 'entries))
        (recent-auto-save-p) buffer-saved-size
        (point) (buffer-string)))
(defun df-vc-coding (n visit)
  (push (list 'coding n visit (df-vc-state)) df-vc-events)
  n)
(defun df-vc-format (_formats n visit)
  (push (list 'format-enter n visit (df-vc-state)) df-vc-events)
  (delete-region (point-min) (point-max))
  (insert "EDIT")
  (when df-vc-valid (goto-char (point-min)))
  (push (list 'format-exit (df-vc-state)) df-vc-events)
  4)
(defun df-vc-after (n)
  (push (list 'after n (df-vc-state)) df-vc-events)
  n)
(let ((file (make-temp-file "df-visit-completion-"))
      (old-format (symbol-function 'format-decode))
      (old-coding (and (fboundp 'after-insert-file-set-coding)
                       (symbol-function 'after-insert-file-set-coding))))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "abc" nil file nil 'silent))
        (fset 'format-decode #'df-vc-format)
        (fset 'after-insert-file-set-coding #'df-vc-coding)
        (mapcar
         (lambda (valid)
           (with-temp-buffer
             (buffer-enable-undo)
             (setq buffer-undo-list nil buffer-saved-size -77)
             (let* ((df-vc-file file) (df-vc-valid valid)
                    (df-vc-events nil)
                    (coding-system-for-read 'utf-8-unix)
                    (after-insert-file-functions (list #'df-vc-after))
                    (result
                     (condition-case err
                         (list 'count (nth 1 (insert-file-contents file t)))
                       (error (list 'error err)))))
               (list valid result (nreverse df-vc-events) (df-vc-state)))))
         '(nil t)))
    (fset 'format-decode old-format)
    (if old-coding (fset 'after-insert-file-set-coding old-coding)
      (fmakunbound 'after-insert-file-set-coding))
    (delete-file file))))
"#####,
        expect![[
            r#####""OK ((nil (error (wrong-type-argument inserted-chars 4)) ((coding 3 t (t nil empty nil 3 1 \"abc\")) (format-enter 3 t (t nil disabled nil 3 1 \"abc\")) (format-exit (t t disabled nil 3 5 \"EDIT\"))) (t t disabled nil 3 5 \"EDIT\")) (t (count 4) ((coding 3 t (t nil empty nil 3 1 \"abc\")) (format-enter 3 t (t nil disabled nil 3 1 \"abc\")) (format-exit (t t disabled nil 3 1 \"EDIT\")) (after 4 (t t disabled nil 3 1 \"EDIT\"))) (t t empty nil 3 1 \"EDIT\")))""#####
        ]],
    );
}

#[test]
fn visit_completion_unlocks_native_files_before_selected_buffer_callbacks() {
    assert_oracle_parity_expect(
        r#####"(progn
(defvar df-vu-origin nil)
(defvar df-vu-other nil)
(defvar df-vu-old-file nil)
(defvar df-vu-input nil)
(defvar df-vu-events nil)
(defvar-local df-vu-local nil)
(defun df-vu-handler (operation &rest args)
  (let ((inhibit-file-name-handlers
         (cons #'df-vu-handler
               (and (eq inhibit-file-name-operation operation)
                    inhibit-file-name-handlers)))
        (inhibit-file-name-operation operation))
    (when (eq operation 'unlock-file)
      (push (list 'unlock
                  (if (equal (car args) df-vu-old-file) 'old 'input)
                  (eq (current-buffer) df-vu-origin) df-vu-local
                  (equal buffer-file-name df-vu-input)
                  (buffer-modified-p) buffer-saved-size)
            df-vu-events))
    (prog1 (apply operation args)
      (when (and (eq operation 'unlock-file)
                 (equal (car args) df-vu-old-file))
        (set-buffer df-vu-other)))))
;; Limit this observer to GNU's native unlock phase; avoid a delegated
;; insert-file-contents handler branch and its second handled pipeline.
(put 'df-vu-handler 'operations '(unlock-file))
(defun df-vu-coding (n visit)
  (push (list 'coding n visit (eq (current-buffer) df-vu-origin)
              df-vu-local (point) (buffer-string)) df-vu-events)
  n)
(defun df-vu-format (_formats n visit)
  (push (list 'format n visit (eq (current-buffer) df-vu-origin)
              df-vu-local (point) (buffer-string)) df-vu-events)
  n)
(let* ((input (make-temp-file "df-visit-unlock-input-"))
       (old-file (make-temp-file "df-visit-unlock-old-"))
       (origin (generate-new-buffer " *df-visit-unlock-origin*"))
       (other (generate-new-buffer " *df-visit-unlock-other*"))
       (create-lockfiles t)
       (lock-file-name-transforms nil)
       (old-lock (make-lock-file-name old-file))
       (input-lock (make-lock-file-name input))
       (old-format (symbol-function 'format-decode))
       (old-coding (and (fboundp 'after-insert-file-set-coding)
                        (symbol-function 'after-insert-file-set-coding))))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "abc" nil input nil 'silent))
        (with-current-buffer other
          (insert "TARGET") (goto-char 1) (setq df-vu-local 'other))
        (lock-file old-file) (lock-file input)
        (fset 'format-decode #'df-vu-format)
        (fset 'after-insert-file-set-coding #'df-vu-coding)
        (with-current-buffer origin
          (buffer-enable-undo) (setq buffer-undo-list nil)
          (setq buffer-file-truename old-file df-vu-local 'origin)
          (let* ((df-vu-origin origin) (df-vu-other other)
                 (df-vu-old-file old-file) (df-vu-input input)
                 (df-vu-events nil)
                 (coding-system-for-read 'utf-8-unix)
                 (after-insert-file-functions nil)
                 (file-name-handler-alist
                  (cons
                   (cons (concat "\\`\\(" (regexp-quote old-file) "\\|"
                                 (regexp-quote input) "\\)\\'")
                         #'df-vu-handler)
                   file-name-handler-alist))
                 (result (condition-case err
                             (list 'count (nth 1 (insert-file-contents input t)))
                           (error (list 'error err)))))
            (list result (eq (current-buffer) other)
                  (nreverse df-vu-events)
                  (with-current-buffer origin
                    (list (equal buffer-file-name input) (buffer-modified-p)
                          buffer-saved-size (point) (buffer-string)))
                  (with-current-buffer other
                    (list (and buffer-file-name t) (point) (buffer-string)))
                  (file-locked-p old-file) (file-locked-p input)
                  (and (or (file-symlink-p old-lock) (file-exists-p old-lock)) t)
                  (and (or (file-symlink-p input-lock) (file-exists-p input-lock)) t)))))
    (fset 'format-decode old-format)
    (if old-coding (fset 'after-insert-file-set-coding old-coding)
      (fmakunbound 'after-insert-file-set-coding))
    (ignore-errors (unlock-file old-file))
    (ignore-errors (unlock-file input))
    (dolist (lock (list old-lock input-lock))
      (when (or (file-symlink-p lock) (file-exists-p lock))
        (delete-file lock)))
    (when (buffer-live-p origin) (kill-buffer origin))
    (when (buffer-live-p other) (kill-buffer other))
    (delete-file old-file) (delete-file input))))
"#####,
        expect![[
            r#####""OK ((count 3) t ((unlock old t origin t nil 3) (unlock input nil other nil t 0) (coding 3 t nil other 1 \"TARGET\") (format 3 t nil other 1 \"TARGET\")) (t nil 3 1 \"abc\") (nil 1 \"TARGET\") nil nil nil nil)""#####
        ]],
    );
}
