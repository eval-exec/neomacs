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

/// A read-only destination barfs after the conversion and must leave the
/// previous `last-coding-system-used` (coding.c:9496 runs only on success).
pub const REGION_DECODE_OTHER_READONLY: &str = r#"(progn
     (setq last-coding-system-used 'sentinel)
     (let ((b (get-buffer-create " pr970-f2ro")))
       (set-buffer b)
       (setq buffer-read-only t)
       (set-buffer (get-buffer-create " pr970-srcro"))
       (erase-buffer)
       (insert "ab")
       (condition-case err
           (decode-coding-region 1 3 'utf-8 b)
         (error err))
       (prog1 last-coding-system-used
         (kill-buffer b))))"#;

pub const REGION_DECODE_OTHER_READONLY_OK: &str = "OK sentinel";
