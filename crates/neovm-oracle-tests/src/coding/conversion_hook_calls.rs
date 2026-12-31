//! How the `:pre-write-conversion` and `:post-read-conversion` functions of a
//! coding system are called (emacs-31.1,
//! a360712c9d272d950d8d8255ef74570f7e90b7d9).
//!
//! `encode_coding_object` and `decode_coding_object` (src/coding.c) call them
//! with `safe_calln` in the buffer `code_conversion_save` prepared.
//! `safe_funcall` (src/eval.c) logs an error and returns nil.  Encoding then
//! continues with the text the function left; decoding checks the nil and
//! signals `wrong-type-argument`.

use crate::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

/// Run BODY with coding system `ch-coding`, whose functions are `ch-pre` and
/// `ch-post`.  `ch-log` calls a function and returns its value, or the error
/// or throw that left it, with the lines it logged.
fn assert_with_hooks(body: &str, expected: Expect) {
    assert_oracle_parity_expect(
        &format!(
            r#"(progn
  (defvar ch-seen nil)
  (defun ch-look ()
    (push (list (replace-regexp-in-string "-[0-9]+\\'" "-N" (buffer-name)) (point) (point-max) enable-multibyte-characters
                inhibit-redisplay inhibit-modification-hooks)
          ch-seen))
  (defun ch-log (thunk)
    (setq ch-seen nil)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (catch 'ch-tag
                   (condition-case err (funcall thunk)
                     (error (list 'signaled err))))))
      (list value (nreverse ch-seen)
            (with-current-buffer (messages-buffer) (buffer-string)))))
  (define-coding-system 'ch-coding "Test." :coding-type 'utf-8 :mnemonic ?c
    :eol-type 'unix :pre-write-conversion 'ch-pre
    :post-read-conversion 'ch-post)
  {body})"#
        ),
        expected,
    );
}

#[test]
fn an_error_while_encoding_keeps_the_text_the_function_left() {
    assert_with_hooks(
        r#"(progn
  (defun ch-pre (from _to)
    (ch-look) (goto-char from) (insert "P:") (error "boom %d" 1))
  (list (ch-log (lambda () (encode-coding-string "h\u00e9" 'ch-coding)))
        (ch-log (lambda () (encode-coding-string "ab" 'ch-coding)))
        (ch-log (lambda ()
                  (with-temp-buffer
                    (insert "xh\u00e9y")
                    (list (encode-coding-region 2 4 'ch-coding)
                          (buffer-string)))))
        (ch-log (lambda ()
                  (with-temp-buffer
                    (insert "xh\u00e9y")
                    (encode-coding-region 2 4 'ch-coding t))))
        (ch-log (lambda ()
                  (let ((file (make-temp-file "ch")) (coding-system-for-write 'ch-coding))
                    (unwind-protect
                        (progn (write-region "h\u00e9" nil file nil 0)
                               (with-temp-buffer
                                 (set-buffer-multibyte nil)
                                 (insert-file-contents-literally file)
                                 (buffer-string)))
                      (delete-file file)))))))"#,
        expect![[
            r#""OK ((\"P:hé\" ((\" *code-conversion-work*\" 3 3 t t t)) \"Error muted by safe_call: (ch-pre 1 3) signaled (error \\\"boom 1\\\")\\n\") (\"ab\" nil \"\") ((5 \"xP:h\\303\\251y\") ((\" *code-conversion-work*\" 3 3 t t t)) \"Error muted by safe_call: (ch-pre 1 3) signaled (error \\\"boom 1\\\")\\n\") (\"P:hé\" ((\" *code-conversion-work*\" 3 3 t t t)) \"Error muted by safe_call: (ch-pre 1 3) signaled (error \\\"boom 1\\\")\\n\") (\"P:hé\" ((\" *code-conversion-work*\" 3 3 t t t)) \"Error muted by safe_call: (ch-pre 1 3) signaled (error \\\"boom 1\\\")\\n\"))""#
        ]],
    );
}

#[test]
fn a_throw_while_encoding_leaves_the_conversion() {
    assert_with_hooks(
        r#"(progn
  (defun ch-pre (_from _to) (throw 'ch-tag 'thrown))
  (list (ch-log (lambda () (encode-coding-string "h\u00e9" 'ch-coding)))
        (progn (defun ch-pre (_from _to) (ch-look))
               (ch-log (lambda () (encode-coding-string "h\u00e9" 'ch-coding))))))"#,
        expect![[
            r#""OK ((thrown nil \"\") (\"hé\" ((\" *code-conversion-work*\" 3 3 t t t)) \"\"))""#
        ]],
    );
}

/// The function may leave its own buffer current: its whole text is encoded,
/// narrowed or not, and the buffer is killed.  A conversion inside the
/// function gets a work buffer of its own.
#[test]
fn the_text_of_the_buffer_the_function_leaves_current_is_encoded() {
    assert_with_hooks(
        r#"(progn
  (defun ch-pre (from to)
    (let ((text (buffer-substring from to)))
      (set-buffer (get-buffer-create "ch-own"))
      (insert "<" text ">")
      (narrow-to-region 2 3)))
  (list (ch-log (lambda () (encode-coding-string "h\u00e9" 'ch-coding)))
        (get-buffer "ch-own")
        (progn (defun ch-pre (_from _to)
                 (ch-look)
                 (when (< (length ch-seen) 3)
                   (insert (string-to-multibyte (encode-coding-string "\u00e8" 'ch-coding)))))
               (ch-log (lambda () (encode-coding-string "h\u00e9" 'ch-coding))))
        (buffer-live-p (get-buffer " *code-conversion-work*"))
        (get-buffer " *code-conversion-work*<2>")))"#,
        expect![[
            r#""OK ((\"<hé>\" nil \"\") nil (\"héèè\" ((\" *code-conversion-work*\" 3 3 t t t) (\" *code-conversion-work*-N\" 2 2 t t t) (\" *code-conversion-work*-N\" 2 2 t t t)) \"\") t nil)""#
        ]],
    );
}

#[test]
fn an_error_while_decoding_is_logged_and_its_nil_is_checked() {
    assert_with_hooks(
        r#"(progn
  (defun ch-post (_length) (ch-look) (insert "P:") (error "boom %d" 2))
  (list (ch-log (lambda () (decode-coding-string "h\303\251" 'ch-coding)))
        (progn (defun ch-post (length) (ch-look) (insert "P:") length)
               (ch-log (lambda () (decode-coding-string "h\303\251" 'ch-coding))))))"#,
        expect![[
            r#""OK (((signaled (wrong-type-argument wholenump nil)) ((\" *code-conversion-work*\" 1 3 t t t)) \"Error muted by safe_call: (ch-post 2) signaled (error \\\"boom 2\\\")\\n\") (\"P:hé\" ((\" *code-conversion-work*\" 1 3 t t t)) \"\"))""#
        ]],
    );
}
