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
/// (precise GC, no stack scan). The leading count is how many times the
/// hook ran: a path that never calls it must not match. Pinned oracle,
/// both the region door and the string door, one hook each.
pub const GC_LATIN1_OTHER_BUFFER: &str = r#"(let ((runs 0)
      (churn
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
                         (lambda (&rest _)
                           (setq runs (1+ runs))
                           (funcall churn))
                         nil t))
             (with-temp-buffer
               (set-buffer-multibyte nil)
               (insert "x\351y\351")
               (if (eq kind 'region)
                   (decode-coding-region 1 5 'latin-1 b)
                 (decode-coding-string "x\351y\351" 'latin-1 nil b)))
             (prog1 (with-current-buffer b (buffer-string))
               (kill-buffer b))))))
    (let ((region (funcall run 'region))
          (string (funcall run 'string)))
      (list runs region string))))"#;

pub const GC_LATIN1_OTHER_BUFFER_OK: &str =
    "OK (2 #(\"xéyé\" 0 4 (charset iso-8859-1)) #(\"xéyé\" 0 4 (charset iso-8859-1)))";

/// The caller's `deactivate-mark` cons stays live across a before-change
/// hook that drops the binding and collects. Six doors: decode/encode
/// string, decode/encode region, and emacs-mule decode via the string and
/// region entries. Each door's hook runs three times. The count is part of
/// the result: a row that only prints the surviving cons passes when no
/// hook ran. Pinned oracle, each door prints
/// `(3 ("(callerval \"keep\")"))`.
pub const GC_DEACTIVATE_MARK_SIX_DOORS: &str = r#"(let ((churn
       (lambda ()
         (let ((junk nil))
           (dotimes (_ 3) (garbage-collect))
           (setq junk nil)
           (dotimes (i 200000)
             (push (list 'junk i (make-string 2 ?q)) junk))
           (garbage-collect))))
      (runs 0)
      (b (generate-new-buffer " pr970-g1b"))
      (caller (generate-new-buffer " pr970-g1c")))
  (with-current-buffer b
    (add-hook 'before-change-functions
              (lambda (&rest _)
                (setq runs (1+ runs))
                (with-current-buffer caller (setq deactivate-mark nil))
                (funcall churn))
              nil t))
  (let ((once
         (lambda (op)
           (let ((before runs)
                 res)
             (dotimes (_ 3)
               (with-current-buffer caller
                 (erase-buffer)
                 (insert "abcd")
                 (setq deactivate-mark (list 'callerval (copy-sequence "keep")))
                 (cond
                  ((eq op 'dcs) (decode-coding-string "xy" 'utf-8 nil b))
                  ((eq op 'dcr) (decode-coding-region 1 3 'utf-8 b))
                  ((eq op 'ecr) (encode-coding-region 1 3 'utf-8 b))
                  ((eq op 'ecs) (encode-coding-string "xy" 'utf-8 nil b))
                  ((eq op 'mule-dcr) (decode-coding-region 1 5 'emacs-mule b))
                  ((eq op 'mule-dcs)
                   (decode-coding-string "abcd" 'emacs-mule nil b))))
               (push (format "%S" (buffer-local-value 'deactivate-mark b)) res))
             (list (- runs before) (delete-dups res))))))
    (prog1 (mapcar once '(dcs dcr ecr ecs mule-dcr mule-dcs))
      (kill-buffer b)
      (kill-buffer caller))))"#;

pub const GC_DEACTIVATE_MARK_SIX_DOORS_OK: &str = r#"OK ((3 ("(callerval \"keep\")")) (3 ("(callerval \"keep\")")) (3 ("(callerval \"keep\")")) (3 ("(callerval \"keep\")")) (3 ("(callerval \"keep\")")) (3 ("(callerval \"keep\")")))"#;

/// Other-buffer decode. The post-read hook drops both variables and
/// collects. The result records that the hook ran once and collected once,
/// that before-change still read the caller's cons, and that the caller's
/// cons is `eq` to the value saved before the call. A row that only prints
/// the before-change text passes when post-read never ran. Pinned oracle:
/// `(1 1 ("(sentinel \"keep\")") "(callerval \"keep\")" t)`.
pub const GC_REGION_CODING_ACROSS_POST_READ: &str = r#"(let ((churn
       (lambda ()
         (let ((junk nil))
           (dotimes (_ 3) (garbage-collect))
           (setq junk nil)
           (dotimes (i 200000)
             (push (list 'junk i (make-string 2 ?q)) junk))
           (garbage-collect))))
      (post-runs 0)
      (gcs 0))
  (fset 'pr970-g2-post
        (lambda (len)
          (setq last-coding-system-used nil)
          (setq deactivate-mark nil)
          (funcall churn)
          (setq gcs (1+ gcs))
          (setq post-runs (1+ post-runs))
          len))
  (define-coding-system 'pr970-g2 "probe"
    :coding-type 'utf-8 :mnemonic ?P
    :post-read-conversion 'pr970-g2-post)
  (let ((b (generate-new-buffer " pr970-g2b"))
        (seen nil)
        (kept nil))
    (with-current-buffer b
      (add-hook 'before-change-functions
                (lambda (&rest _)
                  (push (format "%S" last-coding-system-used) seen))
                nil t))
    (with-temp-buffer
      (insert "abcd")
      (setq deactivate-mark (list 'callerval (copy-sequence "keep")))
      (setq kept deactivate-mark)
      (setq last-coding-system-used (list 'sentinel (copy-sequence "keep")))
      (decode-coding-region 1 3 'pr970-g2 b)
      (prog1 (list post-runs gcs
                   (delete-dups seen)
                   (format "%S" deactivate-mark)
                   (eq kept deactivate-mark))
        (kill-buffer b)))))"#;

pub const GC_REGION_CODING_ACROSS_POST_READ_OK: &str =
    r#"OK (1 1 ("(sentinel \"keep\")") "(callerval \"keep\")" t)"#;

/// In-place utf-8 decode and encode. Hooks see the previous
/// `last-coding-system-used` and the caller's `deactivate-mark`; after-change
/// sees `t` from prepare; the final value is the caller's again. Text is
/// unchanged. Pinned oracle for both doors.
pub const IN_PLACE_CODING_HOOKS: &str = r#"(let ((run
       (lambda (which)
         (with-temp-buffer
           (insert "abcdef")
           (goto-char 5)
           (setq deactivate-mark 'callerval
                 last-coding-system-used 'sentinel)
           (let (log)
             (add-hook 'before-change-functions
                       (lambda (b e)
                         (push (list 'before b e last-coding-system-used
                                     deactivate-mark)
                               log))
                       nil t)
             (add-hook 'after-change-functions
                       (lambda (b e l)
                         (push (list 'after b e l last-coding-system-used
                                     deactivate-mark)
                               log))
                       nil t)
             (if (eq which 'encode)
                 (encode-coding-region 2 4 'utf-8)
               (decode-coding-region 2 4 'utf-8))
             (list (reverse log) deactivate-mark (buffer-string)))))))
  (list (funcall run 'decode) (funcall run 'encode)))"#;

pub const IN_PLACE_CODING_HOOKS_OK: &str = "OK ((((before 2 4 sentinel callerval) (after 2 4 2 sentinel t)) callerval \"abcdef\") (((before 2 4 sentinel callerval) (after 2 4 2 sentinel t)) callerval \"abcdef\"))";

/// In-place encode re-reads the range after before-change. A hook that
/// inserts "Z" at the region start leaves that character in the encoded
/// text. Pinned oracle: `"aZbcdef"`.
///
/// DO NOT MATCH: GNU's in-place decode deletes with the pre-hook byte
/// positions (coding.c:8117-8118). Insert "Z" at 2 on "abcdef", region 2 4,
/// and the pinned oracle's character codes are `(97 0 98 99 100 101 102)`
/// (`"a\0bcdef"`) for utf-8, latin-1, emacs-mule, and undecided. A
/// `save-excursion` insert at point-max prints `(97 0 98 100 101 102 90)`
/// (`"a\0bdefZ"`). The NUL is a gap byte. This row is the encode, which
/// keeps the insertion. See DIVERGENCES.md 220.
pub const IN_PLACE_ENCODE_KEEPS_HOOK_INSERT: &str = r#"(with-temp-buffer
  (insert "abcdef")
  (add-hook 'before-change-functions
            (lambda (&rest _) (goto-char 2) (insert "Z"))
            nil t)
  (encode-coding-region 2 4 'utf-8)
  (buffer-string))"#;

pub const IN_PLACE_ENCODE_KEEPS_HOOK_INSERT_OK: &str = "OK \"aZbcdef\"";

/// In-place emacs-mule decode is the sink door. Hooks see the previous
/// `last-coding-system-used` and the caller's `deactivate-mark`; the final
/// value is the caller's again. Pinned oracle.
pub const IN_PLACE_MULE_DECODE_HOOKS: &str = r#"(with-temp-buffer
  (insert "abcdef")
  (goto-char 5)
  (setq deactivate-mark 'callerval
        last-coding-system-used 'sentinel)
  (let (log)
    (add-hook 'before-change-functions
              (lambda (b e)
                (push (list 'before b e last-coding-system-used deactivate-mark)
                      log))
              nil t)
    (add-hook 'after-change-functions
              (lambda (b e l)
                (push (list 'after b e l last-coding-system-used deactivate-mark)
                      log))
              nil t)
    (decode-coding-region 2 4 'emacs-mule)
    (list (reverse log) deactivate-mark (buffer-string))))"#;

pub const IN_PLACE_MULE_DECODE_HOOKS_OK: &str =
    "OK (((before 2 4 sentinel callerval) (after 2 4 2 sentinel t)) callerval \"abcdef\")";

/// In-place decode with a post-read that inserts "!". The hook runs after
/// after-change, sees `deactivate-mark` `t`, and the caller's value is
/// written afterwards. utf-8 is the generic owner; emacs-mule is the sink.
/// Both print the same transcript on the pinned oracle.
pub const IN_PLACE_POST_READ_MARK_ORDER: &str = r#"(defun pr970-r4-post (len)
  (push (list 'post (buffer-name) (point) deactivate-mark) pr970-r4-log)
  (insert "!")
  len)
(define-coding-system 'pr970-r4-utf "probe"
  :coding-type 'utf-8 :mnemonic ?U
  :post-read-conversion 'pr970-r4-post)
(define-coding-system 'pr970-r4-mule "probe"
  :coding-type 'emacs-mule :mnemonic ?M
  :post-read-conversion 'pr970-r4-post)
(let ((run
       (lambda (coding)
         (let ((b (generate-new-buffer "dst")))
           (with-current-buffer b
             (insert "abcdef")
             (goto-char 5)
             (setq deactivate-mark 'callerval
                   last-coding-system-used 'sentinel
                   pr970-r4-log nil)
             (let (hooks)
               (add-hook 'before-change-functions
                         (lambda (beg end)
                           (push (list 'before beg end (point) deactivate-mark)
                                 hooks))
                         nil t)
               (add-hook 'after-change-functions
                         (lambda (beg end len)
                           (push (list 'after beg end len (point) deactivate-mark)
                                 hooks))
                         nil t)
               (decode-coding-region 2 4 coding)
               (prog1 (list (reverse hooks)
                            (reverse pr970-r4-log)
                            deactivate-mark
                            (buffer-string)
                            (point))
                 (kill-buffer b))))))))
  (list (funcall run 'pr970-r4-utf) (funcall run 'pr970-r4-mule)))"#;

pub const IN_PLACE_POST_READ_MARK_ORDER_OK: &str = "OK ((((before 2 4 2 callerval) (after 2 4 2 2 t) (before 2 2 2 t) (after 2 3 0 3 t)) ((post \"dst\" 2 t)) callerval \"a!bcdef\" 6) (((before 2 4 2 callerval) (after 2 4 2 2 t) (before 2 2 2 t) (after 2 3 0 3 t)) ((post \"dst\" 2 t)) callerval \"a!bcdef\" 6))";

/// A before-change hook selects buffer B once. The primitive then edits B.
/// Pinned oracle, Emacs 31.1 `a360712c9d`. The lists are
/// `(A-text B-text after-log B-point)`. Insert's after-change is
/// `(B-after 2 2 0)`: GNU captures `opoint` before the hook and signals
/// `PT - opoint` afterwards (insdel.c:984-991), which is 0 here.
pub const SWITCH_HOOK_INSERT: &str = r#"(progn
  (setq r4-log nil r4-switched nil)
  (setq r4-a (generate-new-buffer "A"))
  (setq r4-b (generate-new-buffer "B"))
  (with-current-buffer r4-b
    (insert "XYZUVW")
    (goto-char 1)
    (add-hook 'after-change-functions
              (lambda (beg end len) (push (list 'B-after beg end len) r4-log))
              nil t))
  (with-current-buffer r4-a
    (insert "abcdef")
    (goto-char 1)
    (add-hook 'before-change-functions
              (lambda (_b _e)
                (unless r4-switched
                  (setq r4-switched t)
                  (set-buffer r4-b)))
              nil t)
    (goto-char 2)
    (insert "Q"))
  (prog1 (list (with-current-buffer r4-a (buffer-string))
               (with-current-buffer r4-b (buffer-string))
               (reverse r4-log)
               (with-current-buffer r4-b (point)))
    (kill-buffer r4-a)
    (kill-buffer r4-b)))"#;

pub const SWITCH_HOOK_INSERT_OK: &str = "OK (\"abcdef\" \"QXYZUVW\" ((B-after 2 2 0)) 2)";

pub const SWITCH_HOOK_UPCASE: &str = r#"(progn
  (setq r4-log nil r4-switched nil)
  (setq r4-a (generate-new-buffer "A"))
  (setq r4-b (generate-new-buffer "B"))
  (with-current-buffer r4-b
    (insert "xyzuvw")
    (goto-char 1)
    (add-hook 'after-change-functions
              (lambda (beg end len) (push (list 'B-after beg end len) r4-log))
              nil t))
  (with-current-buffer r4-a
    (insert "abcdef")
    (goto-char 1)
    (add-hook 'before-change-functions
              (lambda (_b _e)
                (unless r4-switched
                  (setq r4-switched t)
                  (set-buffer r4-b)))
              nil t)
    (upcase-region 2 4))
  (prog1 (list (with-current-buffer r4-a (buffer-string))
               (with-current-buffer r4-b (buffer-string))
               (reverse r4-log)
               (with-current-buffer r4-b (point)))
    (kill-buffer r4-a)
    (kill-buffer r4-b)))"#;

pub const SWITCH_HOOK_UPCASE_OK: &str = "OK (\"abcdef\" \"xYZuvw\" ((B-after 2 4 2)) 1)";

pub const SWITCH_HOOK_TRANSPOSE: &str = r#"(progn
  (setq r4-log nil r4-switched nil)
  (setq r4-a (generate-new-buffer "A"))
  (setq r4-b (generate-new-buffer "B"))
  (with-current-buffer r4-b
    (insert "XYZUVW")
    (goto-char 1)
    (add-hook 'after-change-functions
              (lambda (beg end len) (push (list 'B-after beg end len) r4-log))
              nil t))
  (with-current-buffer r4-a
    (insert "abcdef")
    (goto-char 1)
    (add-hook 'before-change-functions
              (lambda (_b _e)
                (unless r4-switched
                  (setq r4-switched t)
                  (set-buffer r4-b)))
              nil t)
    (transpose-regions 1 2 3 4))
  (prog1 (list (with-current-buffer r4-a (buffer-string))
               (with-current-buffer r4-b (buffer-string))
               (reverse r4-log)
               (with-current-buffer r4-b (point)))
    (kill-buffer r4-a)
    (kill-buffer r4-b)))"#;

pub const SWITCH_HOOK_TRANSPOSE_OK: &str = "OK (\"abcdef\" \"ZYXUVW\" ((B-after 1 4 3)) 3)";

pub const SWITCH_HOOK_ERASE: &str = r#"(progn
  (setq r4-log nil r4-switched nil)
  (setq r4-a (generate-new-buffer "A"))
  (setq r4-b (generate-new-buffer "B"))
  (with-current-buffer r4-b
    (insert "XY")
    (goto-char 1)
    (add-hook 'after-change-functions
              (lambda (beg end len) (push (list 'B-after beg end len) r4-log))
              nil t))
  (with-current-buffer r4-a
    (insert "abcdef")
    (goto-char 1)
    (add-hook 'before-change-functions
              (lambda (_b _e)
                (unless r4-switched
                  (setq r4-switched t)
                  (set-buffer r4-b)))
              nil t)
    (erase-buffer))
  (prog1 (list (with-current-buffer r4-a (buffer-string))
               (with-current-buffer r4-b (buffer-string))
               (reverse r4-log)
               (with-current-buffer r4-b (point)))
    (kill-buffer r4-a)
    (kill-buffer r4-b)))"#;

pub const SWITCH_HOOK_ERASE_OK: &str = "OK (\"abcdef\" \"\" ((B-after 1 1 2)) 1)";

pub const SWITCH_HOOK_REPLACE_MATCH: &str = r#"(progn
  (setq r4-log nil r4-switched nil)
  (setq r4-a (generate-new-buffer "A"))
  (setq r4-b (generate-new-buffer "B"))
  (with-current-buffer r4-b
    (insert "bb")
    (goto-char 1)
    (add-hook 'after-change-functions
              (lambda (beg end len) (push (list 'B-after beg end len) r4-log))
              nil t))
  (with-current-buffer r4-a
    (insert "aa")
    (goto-char 1)
    (add-hook 'before-change-functions
              (lambda (_b _e)
                (unless r4-switched
                  (setq r4-switched t)
                  (set-buffer r4-b)))
              nil t)
    (goto-char 1)
    (search-forward "a")
    (replace-match "X" t t))
  (prog1 (list (with-current-buffer r4-a (buffer-string))
               (with-current-buffer r4-b (buffer-string))
               (reverse r4-log)
               (with-current-buffer r4-b (point)))
    (kill-buffer r4-a)
    (kill-buffer r4-b)))"#;

pub const SWITCH_HOOK_REPLACE_MATCH_OK: &str = "OK (\"aa\" \"Xb\" ((B-after 1 2 1)) 2)";

/// `insert-file-contents` REPLACE with a once-only before-change `set-buffer`.
/// GNU `del_range_byte` (insdel.c:1902-1938) deletes in the buffer current
/// after the hook, then `insert_from_buffer` (fileio.c:4854-4859) inserts
/// there and puts point back at the insertion start. File "new", A "old",
/// B "keep" → A "old", B "newp", after-log the delete then the insert, B
/// point 1. Pinned oracle, Emacs 31.1 `a360712c9d`.
pub const SWITCH_HOOK_INSERT_FILE: &str = r#"(progn
  (setq r4-log nil r4-switched nil)
  (setq r4-dir (make-temp-file "pr970-ifc" t))
  (with-temp-file (expand-file-name "f" r4-dir) (insert "new"))
  (setq r4-a (generate-new-buffer "A"))
  (setq r4-b (generate-new-buffer "B"))
  (with-current-buffer r4-b
    (insert "keep")
    (goto-char 1)
    (add-hook 'after-change-functions
              (lambda (beg end len) (push (list 'B-after beg end len) r4-log))
              nil t))
  (with-current-buffer r4-a
    (insert "old")
    (goto-char 1)
    (add-hook 'before-change-functions
              (lambda (_b _e)
                (unless r4-switched
                  (setq r4-switched t)
                  (set-buffer r4-b)))
              nil t)
    (insert-file-contents (expand-file-name "f" r4-dir) nil nil nil t))
  (prog1 (list (with-current-buffer r4-a (buffer-string))
               (with-current-buffer r4-b (buffer-string))
               (reverse r4-log)
               (with-current-buffer r4-b (point)))
    (kill-buffer r4-a)
    (kill-buffer r4-b)
    (delete-directory r4-dir t)))"#;

pub const SWITCH_HOOK_INSERT_FILE_OK: &str =
    "OK (\"old\" \"newp\" ((B-after 1 1 3) (B-after 1 4 0)) 1)";

/// `insert-file-contents` runs `decode_coding_gap` (coding.c:7905). That
/// function does not save or restore `Vdeactivate_mark`. The save and the
/// write-back belong to `decode_coding_object` (coding.c:8081, 8260). A
/// `:post-read-conversion` that sets `deactivate-mark` to nil therefore
/// leaves nil, and the binding stays buffer-local. Pinned oracle, Emacs
/// 31.1 `a360712c9d`, profile linux-gtk3:
/// `OK (2 nil t "ab" 1)`.
pub const INSERT_FILE_POST_READ_MARK: &str = r#"(progn
  (fset 'pr970-b3-post (lambda (len) (setq deactivate-mark nil) len))
  (define-coding-system 'pr970-b3 "b3"
    :coding-type 'utf-8 :mnemonic ?B
    :post-read-conversion 'pr970-b3-post)
  (let ((dir (make-temp-file "pr970-b3" t)))
    (unwind-protect
        (progn
          (with-temp-file (expand-file-name "f" dir) (insert "ab"))
          (with-temp-buffer
            (setq deactivate-mark 'callerval
                  coding-system-for-read 'pr970-b3)
            (let ((n (insert-file-contents (expand-file-name "f" dir))))
              (list (nth 1 n) deactivate-mark
                    (local-variable-p 'deactivate-mark)
                    (buffer-string) (point)))))
      (delete-directory dir t))))"#;

pub const INSERT_FILE_POST_READ_MARK_OK: &str = r#"OK (2 nil t "ab" 1)"#;

/// In-place encode with a Lisp pre-write. The pre-write arm deletes through
/// both hooks before the hook runs (coding.c:8349-8353), then the insertion's
/// after-change sees the symbol the pre-write assigned. Point stays 5.
/// Pinned oracle.
pub const IN_PLACE_ENCODE_PRE_WRITE_HOOKS: &str = r#"(progn
  (fset 'pr970-e2-pre
        (lambda (_a _b) (setq last-coding-system-used 'prewrite)))
  (define-coding-system 'pr970-e2 "e2"
    :coding-type 'utf-8 :mnemonic ?E
    :pre-write-conversion 'pr970-e2-pre)
  (with-temp-buffer
    (insert "abcdef")
    (goto-char 5)
    (setq deactivate-mark 'callerval
          last-coding-system-used 'sentinel)
    (let (log)
      (add-hook 'before-change-functions
                (lambda (b e)
                  (push (list 'before b e last-coding-system-used deactivate-mark) log))
                nil t)
      (add-hook 'after-change-functions
                (lambda (b e l)
                  (push (list 'after b e l last-coding-system-used deactivate-mark) log))
                nil t)
      (encode-coding-region 2 4 'pr970-e2)
      (list (reverse log) deactivate-mark (buffer-string) (point)))))"#;

pub const IN_PLACE_ENCODE_PRE_WRITE_HOOKS_OK: &str = r#"OK (((before 2 4 sentinel callerval) (after 2 2 2 sentinel t) (after 2 4 2 prewrite t)) callerval "abcdef" 5)"#;

/// Post-read errors. GNU's `CHECK_FIXNAT` signals `wrong-type-argument`
/// outside `safe_calln`, so `Vdeactivate_mark` stays `t` from prepare
/// (coding.c:8260 is not reached). The caller's value stays `callerval`.
/// utf-8 and an emacs-mule coding-type both print the same other-buffer
/// transcript. Pinned oracle.
pub const POST_READ_ERROR_LEAVES_DESTINATION_MARK: &str = r#"(progn
  (fset 'pr970-e5b-post (lambda (_len) (error "boom")))
  (define-coding-system 'pr970-e5b-utf "e5"
    :coding-type 'utf-8 :mnemonic ?E :post-read-conversion 'pr970-e5b-post)
  (define-coding-system 'pr970-e5b-mule "e5"
    :coding-type 'emacs-mule :mnemonic ?M :post-read-conversion 'pr970-e5b-post)
  (let ((into
         (lambda (coding)
           (let ((b (generate-new-buffer " b")))
             (unwind-protect
                 (progn
                   (with-current-buffer b (setq deactivate-mark 'dstval))
                   (with-temp-buffer
                     (insert "abcdef")
                     (setq deactivate-mark 'callerval)
                     (let ((caught
                            (condition-case err
                                (decode-coding-region 2 4 coding b)
                              (error (list 'error (car err))))))
                       (list caught
                             (buffer-local-value 'deactivate-mark b)
                             (buffer-local-value 'deactivate-mark (current-buffer))
                             (with-current-buffer b (buffer-string))))))
               (kill-buffer b))))))
    (list (funcall into 'pr970-e5b-utf) (funcall into 'pr970-e5b-mule))))"#;

pub const POST_READ_ERROR_LEAVES_DESTINATION_MARK_OK: &str = r#"OK (((error wrong-type-argument) t callerval "bc") ((error wrong-type-argument) t callerval "bc"))"#;

/// In-place emacs-mule post-read error. The region decodes to itself, the
/// error escapes, and `deactivate-mark` stays `t`. Pinned oracle.
pub const POST_READ_ERROR_IN_PLACE_MULE_MARK: &str = r#"(progn
  (fset 'pr970-e5b-post (lambda (_len) (error "boom")))
  (let ((old (coding-system-get 'emacs-mule :post-read-conversion))
        (b (generate-new-buffer " inplace")))
    (unwind-protect
        (progn
          (coding-system-put 'emacs-mule :post-read-conversion 'pr970-e5b-post)
          (with-current-buffer b
            (insert "abcdef")
            (setq deactivate-mark 'callerval)
            (let ((caught
                   (condition-case err
                       (decode-coding-region 2 4 'emacs-mule)
                     (error (list 'error (car err))))))
              (list caught deactivate-mark (buffer-string)))))
      (coding-system-put 'emacs-mule :post-read-conversion old)
      (when (buffer-live-p b) (kill-buffer b)))))"#;

pub const POST_READ_ERROR_IN_PLACE_MULE_MARK_OK: &str =
    r#"OK ((error wrong-type-argument) t "abcdef")"#;

/// After-change selects C, then post-read inserts "!" at the destination
/// origin applied to C. Undo on C was cleared. Both a utf-8 coding-type and
/// an emacs-mule coding-type return 3, C is "!cc", and C's undo is nil.
/// Pinned oracle.
pub const POST_READ_AFTER_SWITCH_INSERTS_IN_THE_CURRENT_BUFFER: &str = r#"(progn
  (let ((once
         (lambda (coding-type)
           (let ((c (generate-new-buffer " c"))
                 (d (generate-new-buffer " d"))
                 (name (intern (format "pr970-e6b-%s" coding-type))))
             (unwind-protect
                 (progn
                   (with-current-buffer c
                     (insert "cc")
                     (setq buffer-undo-list nil))
                   (with-current-buffer d
                     (add-hook 'after-change-functions
                               (lambda (&rest _) (set-buffer c))
                               nil t))
                   (fset 'pr970-e6b-post (lambda (len) (insert "!") len))
                   (define-coding-system name "e6"
                     :coding-type coding-type :mnemonic ?E
                     :post-read-conversion 'pr970-e6b-post)
                   (with-temp-buffer
                     (insert "ab")
                     (list (decode-coding-region 1 3 name d)
                           (with-current-buffer c (buffer-string))
                           (with-current-buffer c buffer-undo-list))))
               (when (buffer-live-p c) (kill-buffer c))
               (when (buffer-live-p d) (kill-buffer d)))))))
    (list (funcall once 'utf-8) (funcall once 'emacs-mule))))"#;

pub const POST_READ_AFTER_SWITCH_INSERTS_IN_THE_CURRENT_BUFFER_OK: &str =
    r#"OK ((3 "!cc" nil) (3 "!cc" nil))"#;

/// Other-buffer encode and decode relocate the insertion to the destination
/// point after before-change. 24 rows: {encode, decode} × {region, string} ×
/// {utf-8, emacs-mule} × {move point to 8, insert Z at point, insert Z at 1}.
/// Destination starts as "0123456789" with point at 3. Source text is "ab".
/// Pinned oracle, every combination.
pub const OTHER_BUFFER_CODING_RELOCATION: &str = r#"(let ((one
       (lambda (op door coding action)
         (let ((src (generate-new-buffer " pr970-src"))
               (dst (generate-new-buffer " pr970-dst")))
           (unwind-protect
               (progn
                 (with-current-buffer dst
                   (insert "0123456789")
                   (goto-char 3)
                   (add-hook 'before-change-functions
                             (lambda (&rest _)
                               (cond
                                ((eq action 'move) (goto-char 8))
                                ((eq action 'at-point) (insert "Z"))
                                ((eq action 'at-1) (goto-char 1) (insert "Z"))))
                             nil t))
                 (with-current-buffer src (insert "ab"))
                 (cond
                  ((and (eq op 'decode) (eq door 'region))
                   (with-current-buffer src (decode-coding-region 1 3 coding dst)))
                  ((and (eq op 'decode) (eq door 'string))
                   (decode-coding-string "ab" coding nil dst))
                  ((and (eq op 'encode) (eq door 'region))
                   (with-current-buffer src (encode-coding-region 1 3 coding dst)))
                  ((and (eq op 'encode) (eq door 'string))
                   (encode-coding-string "ab" coding nil dst)))
                 (list op door coding action
                       (with-current-buffer dst (buffer-string))
                       (with-current-buffer dst (point))))
             (when (buffer-live-p src) (kill-buffer src))
             (when (buffer-live-p dst) (kill-buffer dst)))))))
  (let (rows)
    (dolist (op '(decode encode))
      (dolist (door '(region string))
        (dolist (coding '(utf-8 emacs-mule))
          (dolist (action '(move at-point at-1))
            (push (funcall one op door coding action) rows)))))
    (nreverse rows)))"#;

pub const OTHER_BUFFER_CODING_RELOCATION_OK: &str = r#"OK ((decode region utf-8 move "0123456ab789" 8) (decode region utf-8 at-point "01Zab23456789" 4) (decode region utf-8 at-1 "Zab0123456789" 2) (decode region emacs-mule move "0123456ab789" 8) (decode region emacs-mule at-point "01Zab23456789" 4) (decode region emacs-mule at-1 "Zab0123456789" 2) (decode string utf-8 move "0123456ab789" 8) (decode string utf-8 at-point "01Zab23456789" 4) (decode string utf-8 at-1 "Zab0123456789" 2) (decode string emacs-mule move "0123456ab789" 8) (decode string emacs-mule at-point "01Zab23456789" 4) (decode string emacs-mule at-1 "Zab0123456789" 2) (encode region utf-8 move "0123456ab789" 8) (encode region utf-8 at-point "01Zab23456789" 4) (encode region utf-8 at-1 "Zab0123456789" 2) (encode region emacs-mule move "0123456ab789" 8) (encode region emacs-mule at-point "01Zab23456789" 4) (encode region emacs-mule at-1 "Zab0123456789" 2) (encode string utf-8 move "0123456ab789" 8) (encode string utf-8 at-point "01Zab23456789" 4) (encode string utf-8 at-1 "Zab0123456789" 2) (encode string emacs-mule move "0123456ab789" 8) (encode string emacs-mule at-point "01Zab23456789" 4) (encode string emacs-mule at-1 "Zab0123456789" 2))"#;

// DO NOT MATCH. Other-buffer encode whose before-change switches buffers.
// Destination "0123456789" at point 3, source region "ab", hook
// `(set-buffer other)` with other "XYZUVW". Pinned oracle character codes
// are `(48 49 50 51 52 53 97 98 56 57 0 0)` at point 3: the destination is
// `"012345ab89\0\0"`. The NULs are a stale gap (coding.c:8420-8423). No
// oracle row expects them. An earlier probe with a different setup printed
// `"0123456ab9  "`. See DIVERGENCES.md 220.
