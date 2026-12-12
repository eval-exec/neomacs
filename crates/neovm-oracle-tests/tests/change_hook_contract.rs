// One source for the change-hook rows that both the oracle harness and the
// in-process tests execute. The `OK` strings are the attested GNU results.

pub const CODING_STRING_BUFFER_HOOKS: &str = r#"(let (log)
     (erase-buffer)
     (set (make-local-variable 'before-change-functions)
          (list (lambda (b e) (setq log (cons (list 'before b e (buffer-size)) log)))))
     (set (make-local-variable 'after-change-functions)
          (list (lambda (b e l) (setq log (cons (list 'after b e l (buffer-size)) log)))))
     (insert "<")
     (setq log nil)
     (decode-coding-string "h\303\251 " 'utf-8 nil (current-buffer))
     (let ((decode (reverse log)))
       (setq log nil)
       (encode-coding-string "ab" 'utf-8 nil (current-buffer))
       (list decode (reverse log))))"#;

pub const CODING_STRING_BUFFER_HOOKS_OK: &str =
    "OK (((before 2 2 1) (after 2 5 0 4)) ((before 2 2 4) (after 2 4 0 6)))";

pub const OVERLAY_FETCH_AFTER_INSERT: &str = r#"(progn
     (erase-buffer)
     (insert "abcdefghij")
     (setq hook-log nil)
     (let ((ov (make-overlay 2 5)))
       (overlay-put ov 'modification-hooks
                    (list (lambda (_o after beg end &rest _len)
                            (setq hook-log
                                  (cons (list after beg end (point))
                                        hook-log)))))
       (setq before-change-functions
             (list (lambda (_b _e) (goto-char 1) (insert "XY"))))
       (delete-region 2 5)
       (nreverse hook-log)))"#;

pub const OVERLAY_FETCH_AFTER_INSERT_OK: &str = "OK ((nil 4 7 3) (t 4 4 3))";

/// Destination is not the current buffer, and its `deactivate-mark` differs
/// from the caller's. GNU coding.c:8081 reads the caller, :8260 writes that
/// value into the destination.
pub const DEACTIVATE_MARK_DECODE_OTHER: &str = r#"(progn
     (setq deactivate-mark 'callerval)
     (let ((b (get-buffer-create " pr970-f1d")))
       (decode-coding-string "x" 'utf-8 nil b)
       (prog1 (list deactivate-mark
                    (local-variable-p 'deactivate-mark b)
                    (buffer-local-value 'deactivate-mark b))
         (kill-buffer b))))"#;

pub const DEACTIVATE_MARK_ENCODE_OTHER: &str = r#"(progn
     (setq deactivate-mark 'callerval)
     (let ((b (get-buffer-create " pr970-f1e")))
       (encode-coding-string "x" 'utf-8 nil b)
       (prog1 (list deactivate-mark
                    (local-variable-p 'deactivate-mark b)
                    (buffer-local-value 'deactivate-mark b))
         (kill-buffer b))))"#;

pub const DEACTIVATE_MARK_OTHER_OK: &str = "OK (callerval t callerval)";

/// `code_convert_region` sets `last-coding-system-used` after the object
/// conversion returns (coding.c:9496), so the other buffer's hook still sees
/// the previous value.
pub const REGION_DECODE_OTHER_CODING: &str = r#"(let ((seen nil)
      (b (get-buffer-create " pr970-f2d")))
  (setq last-coding-system-used 'sentinel)
  (set-buffer b)
  (make-local-variable 'after-change-functions)
  (setq after-change-functions
        (list (lambda (&rest _)
                (setq seen (cons last-coding-system-used seen)))))
  (set-buffer (get-buffer-create " pr970-src"))
  (erase-buffer)
  (insert "ab")
  (decode-coding-region 1 3 'utf-8 b)
  (prog1 (list (reverse seen) last-coding-system-used)
    (kill-buffer b)))"#;

pub const REGION_DECODE_OTHER_CODING_OK: &str = "OK ((sentinel) utf-8)";

pub const REGION_ENCODE_OTHER_CODING: &str = r#"(let ((seen nil)
      (b (get-buffer-create " pr970-f2e")))
  (setq last-coding-system-used 'sentinel)
  (set-buffer b)
  (make-local-variable 'before-change-functions)
  (setq before-change-functions
        (list (lambda (&rest _)
                (setq seen (cons (list 'b last-coding-system-used) seen)))))
  (set-buffer (get-buffer-create " pr970-src2"))
  (erase-buffer)
  (insert "ab")
  (encode-coding-region 1 3 'utf-8 b)
  (prog1 (list seen last-coding-system-used)
    (kill-buffer b)))"#;

pub const REGION_ENCODE_OTHER_CODING_OK: &str = "OK (((b sentinel)) utf-8)";

/// A read-only destination barfs inside `prepare_to_modify_buffer`, before
/// `code_conversion_save` records the caller (coding.c:8147, then 8151).
/// The error is `buffer-read-only`, the destination stays current, and
/// `last-coding-system-used` is still the previous value (coding.c:9496
/// runs only on success). Printed by the pinned oracle:
/// `(buffer-read-only t sentinel)`.
pub const REGION_DECODE_OTHER_READONLY: &str = r#"(progn
     (setq last-coding-system-used 'sentinel)
     (let ((b (generate-new-buffer " pr970-ro-decode")))
       (with-current-buffer b
         (insert "0123456789")
         (goto-char 3)
         (setq buffer-read-only t))
       (with-temp-buffer
         (insert "ab")
         (let ((err (condition-case err
                        (progn (decode-coding-region 1 3 'utf-8 b) 'no-error)
                      (error (car err)))))
           (prog1 (list err (eq (current-buffer) b) last-coding-system-used)
             (kill-buffer b))))))"#;

pub const REGION_DECODE_OTHER_READONLY_OK: &str = "OK (buffer-read-only t sentinel)";

/// Encode records `code_conversion_save` before prepare (coding.c:8372,
/// then 8420), so the same read-only barf restores the caller.
/// Pinned oracle: `(buffer-read-only nil sentinel)`.
pub const REGION_ENCODE_OTHER_READONLY: &str = r#"(progn
     (setq last-coding-system-used 'sentinel)
     (let ((b (generate-new-buffer " pr970-ro-encode")))
       (with-current-buffer b
         (insert "0123456789")
         (goto-char 3)
         (setq buffer-read-only t))
       (with-temp-buffer
         (insert "ab")
         (let ((err (condition-case err
                        (progn (encode-coding-region 1 3 'utf-8 b) 'no-error)
                      (error (car err)))))
           (prog1 (list err (eq (current-buffer) b) last-coding-system-used)
             (kill-buffer b))))))"#;

pub const REGION_ENCODE_OTHER_READONLY_OK: &str = "OK (buffer-read-only nil sentinel)";

/// `decode-coding-string` into a read-only buffer uses the same decode
/// prepare. Pinned oracle: `(buffer-read-only t sentinel)`.
pub const STRING_DECODE_OTHER_READONLY: &str = r#"(progn
     (setq last-coding-system-used 'sentinel)
     (let ((b (generate-new-buffer " pr970-ro-string")))
       (with-current-buffer b
         (insert "0123456789")
         (goto-char 3)
         (setq buffer-read-only t))
       (with-temp-buffer
         (insert "ab")
         (let ((err (condition-case err
                        (progn (decode-coding-string "xy" 'utf-8 nil b) 'no-error)
                      (error (car err)))))
           (prog1 (list err (eq (current-buffer) b) last-coding-system-used)
             (kill-buffer b))))))"#;

pub const STRING_DECODE_OTHER_READONLY_OK: &str = "OK (buffer-read-only t sentinel)";

/// emacs-mule decode uses the sink door and the same prepare-before-unwind
/// order. Pinned oracle: `(buffer-read-only t sentinel)`.
pub const MULE_DECODE_OTHER_READONLY: &str = r#"(progn
     (setq last-coding-system-used 'sentinel)
     (let ((b (generate-new-buffer " pr970-ro-mule")))
       (with-current-buffer b
         (insert "0123456789")
         (goto-char 3)
         (setq buffer-read-only t))
       (with-temp-buffer
         (insert "ab")
         (let ((err (condition-case err
                        (progn (decode-coding-region 1 3 'emacs-mule b) 'no-error)
                      (error (car err)))))
           (prog1 (list err (eq (current-buffer) b) last-coding-system-used)
             (kill-buffer b))))))"#;

pub const MULE_DECODE_OTHER_READONLY_OK: &str = "OK (buffer-read-only t sentinel)";

/// After-change that switches buffers. Decode writes the caller's saved
/// `deactivate-mark` into the buffer the hook left current (coding.c:8260):
/// destination stays `t` from prepare, and the other buffer receives
/// `callerval`. Pinned oracle: `(t callerval)`.
pub const DEACTIVATE_MARK_SWITCH_DECODE: &str = r#"(let ((b (generate-new-buffer " pr970-d3d"))
      (o (generate-new-buffer " pr970-d3o")))
  (with-current-buffer o (setq deactivate-mark 'otherval))
  (with-current-buffer b
    (setq deactivate-mark 'dstval)
    (add-hook 'after-change-functions (lambda (&rest _) (set-buffer o)) nil t))
  (with-temp-buffer
    (insert "abcd")
    (setq deactivate-mark 'callerval)
    (decode-coding-region 1 3 'utf-8 b)
    (prog1 (list (buffer-local-value 'deactivate-mark b)
                 (buffer-local-value 'deactivate-mark o))
      (kill-buffer b)
      (kill-buffer o))))"#;

pub const DEACTIVATE_MARK_SWITCH_DECODE_OK: &str = "OK (t callerval)";

/// Encode puts the destination back after after-change (coding.c:8464-8470)
/// and then writes (8518). The hook's buffer keeps `otherval`; the
/// destination receives `callerval`. Pinned oracle: `(callerval otherval)`.
pub const DEACTIVATE_MARK_SWITCH_ENCODE: &str = r#"(let ((b (generate-new-buffer " pr970-d3e"))
      (o (generate-new-buffer " pr970-d3eo")))
  (with-current-buffer o (setq deactivate-mark 'otherval))
  (with-current-buffer b
    (setq deactivate-mark 'dstval)
    (add-hook 'after-change-functions (lambda (&rest _) (set-buffer o)) nil t))
  (with-temp-buffer
    (insert "abcd")
    (setq deactivate-mark 'callerval)
    (encode-coding-region 1 3 'utf-8 b)
    (prog1 (list (buffer-local-value 'deactivate-mark b)
                 (buffer-local-value 'deactivate-mark o))
      (kill-buffer b)
      (kill-buffer o))))"#;

pub const DEACTIVATE_MARK_SWITCH_ENCODE_OK: &str = "OK (callerval otherval)";

/// Latin-1 decode into another buffer, with a before-change hook that
/// forces a collection. The inserted text keeps `(charset iso-8859-1)`.
/// The converted string is a heap object the hook can otherwise collect
/// (precise GC, no stack scan). Pinned oracle, both the region door and
/// the string door: `#("xéyé" 0 4 (charset iso-8859-1))`.
pub const GC_LATIN1_OTHER_BUFFER: &str = r#"(let ((churn
       (lambda ()
         (let ((junk nil))
           (dotimes (n 3) (garbage-collect))
           (dotimes (i 200000) (push (list 'junk i) junk))
           (garbage-collect)))))
  (let ((run
         (lambda (kind)
           (let ((b (generate-new-buffer " pr970-gc")))
             (with-current-buffer b
               (add-hook 'before-change-functions
                         (lambda (&rest _) (funcall churn))
                         nil t))
             (with-temp-buffer
               (set-buffer-multibyte nil)
               (insert "x\351y\351")
               (if (eq kind 'region)
                   (decode-coding-region 1 5 'latin-1 b)
                 (decode-coding-string "x\351y\351" 'latin-1 nil b)))
             (prog1 (with-current-buffer b (buffer-string))
               (kill-buffer b))))))
    (list (funcall run 'region) (funcall run 'string))))"#;

pub const GC_LATIN1_OTHER_BUFFER_OK: &str =
    "OK (#(\"xéyé\" 0 4 (charset iso-8859-1)) #(\"xéyé\" 0 4 (charset iso-8859-1)))";
