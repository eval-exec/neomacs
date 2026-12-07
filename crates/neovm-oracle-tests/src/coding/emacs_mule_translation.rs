//! GNU Mule translation over annotated integer workspaces.
//!
//! Pinned GNU a360712c9d27, src/coding.c:6862-7078,7253-7307,7398-7429:
//! sequence matching sees annotation words and retains incomplete integer
//! prefixes between workspace refills, then finalizes them per conversion.
//! Annotations retain original-workspace coordinates after text translation.
//! Exact embedded forms were run through the checked GNU 31.1 normalizer.

use crate::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

const HELPERS: &str = r###"(defun dispfix--props (s)
  (let ((i 0) (len (length s)) (res nil))
    (while (< i len)
      (let* ((next (or (next-property-change i s) len))
             (plist (text-properties-at i s)))
        (when plist
          (push (list i next plist) res))
        (setq i next)))
    (nreverse res)))

(defun dispfix--make-tbl (entries)
  (let ((tbl (make-char-table 'translation-table)))
    (dolist (e entries)
      (aset tbl (car e) (cdr e)))
    tbl))"###;

fn assert_translation(form: &str, expected: Expect) {
    let form = format!("(progn\n{HELPERS}\n{form}\n)");
    assert_oracle_parity_expect(&form, expected);
}

#[test]
fn emacs_mule_translation_charset_annotation_blocks_sequence() {
    assert_translation(
        r###"(let* ((t1 (dispfix--make-tbl '((233 . (([233 97] . ?Z))))))
       (s1 (let ((standard-translation-table-for-decode t1)
                 (enable-character-translation t))
             (decode-coding-string (unibyte-string #x81 #xe9 ?a) 'emacs-mule)))
       (p1 (list (string-to-list s1) (dispfix--props s1))))
  (cons 'p1 p1))"###,
        expect![[r###""OK (p1 (233 97) ((0 1 (charset latin-iso8859-1))))""###]],
    );
}

#[test]
fn emacs_mule_translation_charset_barrier_at_workspace_edge() {
    assert_translation(
        r###"(let* ((t2 (dispfix--make-tbl `((233 . (([233 ,(unibyte-char-to-multibyte #xff)] . ?Q))))))
       (src2 (concat (make-string 16367 ?x) (unibyte-string #x81 #xe9 #xff)))
       (s2 (let ((standard-translation-table-for-decode t2)
                 (enable-character-translation t))
             (decode-coding-string src2 'emacs-mule)))
       (p2 (list (length s2) (string-to-list (substring s2 (- (length s2) 3)))
                 (dispfix--props (substring s2 16365)))))
  (cons 'p2 p2))"###,
        expect![[r###""OK (p2 16369 (120 233 4194303) ((2 3 (charset latin-iso8859-1))))""###]],
    );
}

#[test]
fn emacs_mule_translation_incomplete_prefix_retains_workspace_occupancy() {
    assert_translation(
        r###"(let* ((t3 (dispfix--make-tbl '((?a . (([?a ?b] . ?W))))))
       (p3 (mapcar
            (lambda (n)
              (let* ((src (concat (make-string n ?x) "ab" (unibyte-string #x81 #xe9)
                                  (make-string 16362 ?y) (unibyte-string #x81 #xe9)))
                     (res (let ((standard-translation-table-for-decode t3)
                                (enable-character-translation t))
                            (decode-coding-string src 'emacs-mule)))
                     (tail-start (- n 1)))
                (list n (length res)
                      (string-to-list (substring res tail-start (+ tail-start 6)))
                      (dispfix--props (substring res tail-start)))))
            '(16366 16367 16368))))
  (cons 'p3 p3))"###,
        expect![[
            r###""OK (p3 (16366 32731 (120 87 233 121 121 121) ((2 3 (charset latin-iso8859-1)) (16365 16366 (charset latin-iso8859-1)))) (16367 32732 (120 87 233 121 121 121) ((3 4 (charset latin-iso8859-1)) (16365 16366 (charset latin-iso8859-1)))) (16368 32733 (120 87 233 121 121 121) ((3 4 (charset latin-iso8859-1)) (16365 16366 (charset latin-iso8859-1)))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_eof_keeps_incomplete_candidate_order() {
    assert_translation(
        r###"(let* ((t4 (dispfix--make-tbl '((?a . (([?a ?b ?c] . ?X) ([?a ?b] . ?Y))))))
       (p4 (let ((standard-translation-table-for-decode t4)
                 (enable-character-translation t))
             (list
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "ab") 'emacs-mule))
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "abc") 'emacs-mule))))))
  (cons 'p4 p4))"###,
        expect![[r###""OK (p4 (4194303 97 98) (4194303 88))""###]],
    );
}

#[test]
fn emacs_mule_translation_chained_tables_match_original_head() {
    assert_translation(
        r###"(let* ((t5a (dispfix--make-tbl '((?a . ?b))))
       (t5b (dispfix--make-tbl '((?b . (([?a ?c] . ?Z) ([?b ?c] . ?W))))))
       (p5 (let ((standard-translation-table-for-decode (list t5a t5b))
                 (enable-character-translation t))
             (list
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "ac") 'emacs-mule))
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "ax") 'emacs-mule))
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "bc") 'emacs-mule))))))
  (cons 'p5 p5))"###,
        expect![[r###""OK (p5 (4194303 90) (4194303 98 120) (4194303 87))""###]],
    );
}

#[test]
fn emacs_mule_translation_annotations_keep_original_coordinates_and_errors() {
    assert_translation(
        r###"(let* ((t6-exp (dispfix--make-tbl '((?a . [?P ?Q]))))
       (t6-con (dispfix--make-tbl '((?a . (([?a ?b] . ?Z))))))
       (src6-lat (concat "ab" (unibyte-string #x81 #xe9) "cd"))
       (src6-cmp (concat "ab" (unibyte-string #x80 #xf2 #xa4 #xa2) "ef" "----"))
       (p6 (let ((enable-character-translation t))
             (list
              (let* ((standard-translation-table-for-decode t6-exp)
                     (s (decode-coding-string src6-lat 'emacs-mule)))
                (list 'exp-lat (string-to-list s) (dispfix--props s)))
              (let* ((standard-translation-table-for-decode t6-con)
                     (s (decode-coding-string src6-lat 'emacs-mule)))
                (list 'con-lat (string-to-list s) (dispfix--props s)))
              (let* ((standard-translation-table-for-decode t6-exp)
                     (s (decode-coding-string src6-cmp 'emacs-mule)))
                (list 'exp-cmp (string-to-list s) (dispfix--props s)))
              (let* ((standard-translation-table-for-decode t6-con)
                     (s (decode-coding-string src6-cmp 'emacs-mule)))
                (list 'con-cmp (string-to-list s) (dispfix--props s)))
              ;; Contraction at end of Latin run where raw pos exceeds translated length
              (let ((standard-translation-table-for-decode t6-con))
                (condition-case err
                    (let ((s (decode-coding-string (concat "ab" (unibyte-string #x81 #xe9)) 'emacs-mule)))
                      (list 'con-end-ok (string-to-list s) (dispfix--props s)))
                  (error (list 'con-end-err err))))))))
  (cons 'p6 p6))"###,
        expect![[
            r###""OK (p6 (exp-lat (80 81 98 233 99 100) ((2 3 (charset latin-iso8859-1)))) (con-lat (90 233 99 100) ((2 3 (charset latin-iso8859-1)))) (exp-cmp (80 81 98 101 102 45 45 45 45) ((2 4 (composition ((2)))))) (con-cmp (90 101 102 45 45 45 45) ((2 4 (composition ((2)))))) (con-end-err (args-out-of-range 3 4)))""###
        ]],
    );
}

#[test]
fn utf8_decode_translation_chained_tables_match_original_head() {
    assert_translation(
        r###"(let* ((first (dispfix--make-tbl '((?a . ?b))))
       (second (dispfix--make-tbl '((?b . (([?a ?c] . ?Z) ([?b ?c] . ?W))))))
       (standard-translation-table-for-decode (list first second))
       (enable-character-translation t))
  (mapcar (lambda (suffix)
            (string-to-list
             (decode-coding-string (concat (unibyte-string #xc3 #xa9) suffix) 'utf-8-unix)))
          '("ac" "ax" "bc")))"###,
        expect![[r###""OK ((233 90) (233 98 120) (233 87))""###]],
    );
}

#[test]
fn emacs_mule_translation_registered_tables_and_enable_flag() {
    assert_translation(
        r###"(let* ((first (dispfix--make-tbl '((?a . ?b))))
       (second (dispfix--make-tbl '((?b . (([?a ?c] . ?Z) ([?b ?c] . ?W))))))
       (source (concat (unibyte-string #xff) "ac")))
  (define-coding-system 'neomacs-mule20145-tables "Translation table controls"
    :coding-type 'emacs-mule :mnemonic ?T :charset-list 'emacs-mule :eol-type 'unix)
  (coding-system-put 'neomacs-mule20145-tables :decode-translation-table first)
  (let ((enable-character-translation t))
    (list
     (let ((standard-translation-table-for-decode second))
       (string-to-list (decode-coding-string source 'neomacs-mule20145-tables)))
     (let ((standard-translation-table-for-decode (list second)))
       (string-to-list (decode-coding-string source 'neomacs-mule20145-tables)))
     (progn
       (define-translation-table 'neomacs-mule20145-first first)
       (define-translation-table 'neomacs-mule20145-second second)
       (coding-system-put 'neomacs-mule20145-tables :decode-translation-table
                          '(neomacs-mule20145-first neomacs-mule20145-second))
       (let ((standard-translation-table-for-decode nil))
         (string-to-list (decode-coding-string source 'neomacs-mule20145-tables))))
     (let ((enable-character-translation nil)
           (standard-translation-table-for-decode second))
       (string-to-list (decode-coding-string source 'neomacs-mule20145-tables))))))"###,
        expect![[r###""OK ((4194303 90) (4194303 98 99) (4194303 90) (4194303 97 99))""###]],
    );
}

#[test]
fn emacs_mule_translation_matched_nil_target_consumes_sequence_once() {
    assert_translation(
        r###"(let* ((table (make-translation-table-from-alist (list (cons [?a ?b] nil))))
       (standard-translation-table-for-decode table)
       (enable-character-translation t))
  (list (string-to-list
         (decode-coding-string (concat (unibyte-string #xff) "ab---") 'emacs-mule-unix))
        (string-to-list
         (decode-coding-string (concat (unibyte-string #xff) "ax---") 'emacs-mule-unix))))"###,
        expect![[r###""OK ((4194303 97 45 45 45) (4194303 97 120 45 45 45))""###]],
    );
}

#[test]
fn emacs_mule_translation_region_prefix_suffix_and_contraction_end() {
    assert_translation(
        r###"(progn
(defun neomacs-mule20145-region (multibyte prefix suffix source table)
  (with-temp-buffer
    (set-buffer-multibyte multibyte)
    (insert prefix)
    (let ((start (point)))
      (insert source)
      (let ((end (point)))
        (insert suffix)
        (let* ((enable-character-translation t)
               (standard-translation-table-for-decode table)
               (result (condition-case err
                           (list 'ok (decode-coding-region start end 'emacs-mule-unix))
                         (error (list 'error err))))
               (text (buffer-substring (point-min) (point-max))))
          (list multibyte prefix suffix result (multibyte-string-p text)
                (string-to-list text) (dispfix--props text)))))))
(let ((contraction (dispfix--make-tbl '((?a . (([?a ?b] . ?Z))))))
      (barrier (dispfix--make-tbl '((233 . (([233 97] . ?Z)))))))
  (list
   (neomacs-mule20145-region t "PRE" "SUFFIX" (concat "ab" (unibyte-string #x81 #xe9)) contraction)
   (neomacs-mule20145-region t "PRE" "" (concat "ab" (unibyte-string #x81 #xe9)) contraction)
   (neomacs-mule20145-region nil "PRE" "SUFFIX" (concat "ab" (unibyte-string #x81 #xe9)) contraction)
   (neomacs-mule20145-region nil "PRE" "" (concat "ab" (unibyte-string #x81 #xe9)) contraction)
   (neomacs-mule20145-region t "PRE" "SUFFIX" (unibyte-string #x81 #xe9 ?a) barrier))))"###,
        expect![[
            r###""OK ((t \"PRE\" \"SUFFIX\" (ok 2) t (80 82 69 90 233 83 85 70 70 73 88) ((5 6 (charset latin-iso8859-1)))) (t \"PRE\" \"\" (error (args-out-of-range 6 7)) t (80 82 69 90 233) nil) (nil \"PRE\" \"SUFFIX\" (ok 2) nil (80 82 69 90 195 169 83 85 70 70 73 88) ((5 6 (charset latin-iso8859-1)))) (nil \"PRE\" \"\" (ok 2) nil (80 82 69 90 195 169) ((5 6 (charset latin-iso8859-1)))) (t \"PRE\" \"SUFFIX\" (ok 2) t (80 82 69 233 97 83 85 70 70 73 88) ((3 4 (charset latin-iso8859-1)))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_conversion_end_vs_composition_state_survives_gc() {
    assert_translation(
        r###"(progn
(defun neomacs-mule20145-filter (process text)
  (process-put process 'aggregate
               (concat (or (process-get process 'aggregate) "") text)))
(defun neomacs-mule20145-process-phases (first second expected-first expected)
  (let ((read-process-output-max 4096)
        (process-adaptive-read-buffering nil)
        process first-length)
    (unwind-protect
        (progn
          (setq process
                (make-process :name "mule-translation20145-phases"
                              :command (list (executable-find "cat"))
                              :buffer nil :connection-type 'pipe
                              :coding '(emacs-mule-unix . no-conversion)
                              :noquery t :sentinel #'ignore
                              :filter #'neomacs-mule20145-filter))
          (process-put process 'aggregate "")
          (process-send-string process first)
          (let ((attempt 0))
            (while (and (< (length (process-get process 'aggregate)) expected-first)
                        (process-live-p process) (< attempt 200))
              (accept-process-output process 0.02)
              (setq attempt (1+ attempt))))
          (setq first-length (length (process-get process 'aggregate)))
          (garbage-collect)
          (process-put process 'gc-done t)
          (process-send-string process second)
          (process-send-eof process)
          (let ((attempt 0))
            (while (and (process-live-p process) (< attempt 300))
              (accept-process-output process 0.02)
              (setq attempt (1+ attempt))))
          (let ((attempt 0) (more t))
            (while (and more (< attempt 100))
              (setq more (accept-process-output process 0)
                    attempt (1+ attempt))))
          (let ((text (process-get process 'aggregate)))
            (list (list 'first first-length)
                  (list 'total (length text) (string-bytes text)
                        (equal (substring-no-properties text) expected))
                  (list 'properties (dispfix--props text))
                  (list 'gc (process-get process 'gc-done))
                  (list 'status (process-status process) (process-exit-status process)))))
      (when process (ignore-errors (delete-process process))))))
(let* ((standard-translation-table-for-decode (dispfix--make-tbl '((?a . (([?a ?b] . ?W))))))
       (enable-character-translation t)
       (prefix (make-string 100 ?x))
       (padding (make-string 200 ?-))
       (first (concat prefix (unibyte-string #xff) "a"))
       (second (concat "b" padding))
       (raw-ff (string (unibyte-char-to-multibyte #xff)))
       (one (decode-coding-string (concat first second) 'emacs-mule-unix)))
  (list
   (list 'one-conversion (length one)
         (equal (substring-no-properties one) (concat prefix raw-ff "W" padding))
         (dispfix--props one))
   (list 'separate-conversions
         (neomacs-mule20145-process-phases first second 102 (concat prefix raw-ff "ab" padding)))
   (list 'composition-pending
         (neomacs-mule20145-process-phases
          (concat prefix (unibyte-string #x80 #xf2 #xa4 #xa4) "a")
          (concat "bcd" padding) 100 (concat prefix "Wcd" padding))))))"###,
        expect![[
            r###""OK ((one-conversion 302 t nil) (separate-conversions ((first 102) (total 303 304 t) (properties nil) (gc t) (status exit 0))) (composition-pending ((first 100) (total 303 303 t) (properties ((100 104 (composition ((4)))))) (gc t) (status exit 0))))""###
        ]],
    );
}

// GNU coding.c:7364-7376,7483-7486,8099-8110,8215-8268: grouped
// undo and endpoint marker restoration happen only on successful completion.
// The annotation error retains partial text, original conversion point and undo=t.

#[test]
fn emacs_mule_translation_region_marker_point_and_grouped_undo() {
    assert_translation(
        r###"(progn
(defun neomacs-mule20145-undo-data (value markers)
  (cond ((markerp value)
         (let ((name (car (rassq value markers))))
           (if name (list 'marker name)
             (list 'unknown-marker (marker-position value) (marker-insertion-type value)))))
        ((stringp value)
         (list 'text (multibyte-string-p value) (string-to-list value)))
        ((consp value)
         (cons (neomacs-mule20145-undo-data (car value) markers)
               (neomacs-mule20145-undo-data (cdr value) markers)))
        (t value)))
(defun neomacs-mule20145-marker-facts (markers)
  (mapcar (lambda (entry)
            (list (car entry) (marker-position (cdr entry))
                  (marker-insertion-type (cdr entry))))
          markers))
(progn
(defun neomacs-mule20145-region-state (suffix)
  (with-temp-buffer
    (buffer-enable-undo)
    (insert "PRE")
    (let ((from (point)))
      (insert "ab" (unibyte-string #x81 #xe9))
      (let ((to (point)))
        (insert suffix)
        (let* ((markers (list (cons 'from-nil (copy-marker from nil))
                              (cons 'from-t (copy-marker from t))
                              (cons 'to-nil (copy-marker to nil))
                              (cons 'to-t (copy-marker to t))
                              (cons 'interior (copy-marker (1+ from) nil))))
               (origin (point))
               (enable-character-translation t)
               (standard-translation-table-for-decode
                (dispfix--make-tbl '((?a . (([?a ?b] . ?Z)))))))
          (setq buffer-undo-list nil)
          (let* ((result (condition-case err
                             (list 'ok (decode-coding-region from to 'emacs-mule-unix))
                           (error (list 'error err))))
                 (text (buffer-substring (point-min) (point-max))))
            (list suffix (list 'origin origin 'point (point)) result
                  (string-to-list text) (dispfix--props text)
                  (neomacs-mule20145-marker-facts markers)
                  (neomacs-mule20145-undo-data buffer-undo-list markers))))))))
(list (neomacs-mule20145-region-state "SUFFIX")
      (neomacs-mule20145-region-state "")))
)"###,
        expect![[
            r###""OK ((\"SUFFIX\" (origin 14 point 12) (ok 2) (80 82 69 90 233 83 85 70 70 73 88) ((5 6 (charset latin-iso8859-1))) ((from-nil 4 nil) (from-t 4 t) (to-nil 6 nil) (to-t 6 t) (interior 4 nil)) ((4 . 6) ((text t (97 98 4194177 4194281)) . 4) ((marker from-t) . 4) ((marker to-nil) . -4) ((marker interior) . -1))) (\"\" (origin 8 point 4) (error (args-out-of-range 6 7)) (80 82 69 90 233) nil ((from-nil 4 nil) (from-t 6 t) (to-nil 4 nil) (to-t 6 t) (interior 4 nil)) t))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_explicit_buffer_point_markers_and_undo() {
    assert_translation(
        r###"(progn
(defun neomacs-mule20145-undo-data (value markers)
  (cond ((markerp value)
         (let ((name (car (rassq value markers))))
           (if name (list 'marker name)
             (list 'unknown-marker (marker-position value) (marker-insertion-type value)))))
        ((stringp value)
         (list 'text (multibyte-string-p value) (string-to-list value)))
        ((consp value)
         (cons (neomacs-mule20145-undo-data (car value) markers)
               (neomacs-mule20145-undo-data (cdr value) markers)))
        (t value)))
(defun neomacs-mule20145-marker-facts (markers)
  (mapcar (lambda (entry)
            (list (car entry) (marker-position (cdr entry))
                  (marker-insertion-type (cdr entry))))
          markers))
(progn
(defun neomacs-mule20145-explicit-buffer-state (suffix)
  (with-temp-buffer
    (buffer-enable-undo)
    (insert "PRE" suffix)
    (goto-char 4)
    (let* ((from (point))
           (to (point-max))
           (markers (list (cons 'from-nil (copy-marker from nil))
                          (cons 'from-t (copy-marker from t))
                          (cons 'to-nil (copy-marker to nil))
                          (cons 'to-t (copy-marker to t))
                          (cons 'prefix (copy-marker 2 nil))))
           (enable-character-translation t)
           (standard-translation-table-for-decode
            (dispfix--make-tbl '((?a . (([?a ?b] . ?Z)))))))
      (setq buffer-undo-list nil)
      (let* ((result (condition-case err
                         (list 'ok (decode-coding-string
                                    (concat "ab" (unibyte-string #x81 #xe9))
                                    'emacs-mule-unix nil (current-buffer)))
                       (error (list 'error err))))
             (text (buffer-substring (point-min) (point-max))))
        (list suffix (point) result (string-to-list text) (dispfix--props text)
              (neomacs-mule20145-marker-facts markers)
              (neomacs-mule20145-undo-data buffer-undo-list markers))))))
(list (neomacs-mule20145-explicit-buffer-state "SUFFIX")
      (neomacs-mule20145-explicit-buffer-state "")))
)"###,
        expect![[
            r###""OK ((\"SUFFIX\" 4 (ok 2) (80 82 69 90 233 83 85 70 70 73 88) ((5 6 (charset latin-iso8859-1))) ((from-nil 4 nil) (from-t 6 t) (to-nil 12 nil) (to-t 12 t) (prefix 2 nil)) ((4 . 6))) (\"\" 4 (error (args-out-of-range 6 7)) (80 82 69 90 233) nil ((from-nil 4 nil) (from-t 6 t) (to-nil 4 nil) (to-t 6 t) (prefix 2 nil)) t))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_unibyte_buffer_undo_and_after_change_use_logical_count() {
    assert_translation(
        r###"(progn
(defvar neomacs-mule20145-hook-events nil)
(defun neomacs-mule20145-unibyte-after-change (beg end oldlen)
  (push (list beg end oldlen) neomacs-mule20145-hook-events))
(defun neomacs-mule20145-unibyte-undo (value markers)
  (cond ((markerp value)
         (let ((name (car (rassq value markers))))
           (if name (list 'marker name)
             (list 'unknown-marker (marker-position value) (marker-insertion-type value)))))
        ((stringp value)
         (list 'text (multibyte-string-p value) (string-to-list value)))
        ((consp value)
         (cons (neomacs-mule20145-unibyte-undo (car value) markers)
               (neomacs-mule20145-unibyte-undo (cdr value) markers)))
        (t value)))
(defun neomacs-mule20145-unibyte-state (region suffix)
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (buffer-enable-undo)
    (insert "PRE")
    (let* ((from (point))
           (source (concat "ab" (unibyte-string #x81 #xe9))))
      (when region (insert source))
      (let ((old-end (point)))
        (insert suffix)
        (unless region (goto-char from))
        (let* ((to (if region old-end (point-max)))
               (origin (point))
               (markers (list (cons 'from-nil (copy-marker from nil))
                              (cons 'from-t (copy-marker from t))
                              (cons 'to-nil (copy-marker to nil))
                              (cons 'to-t (copy-marker to t))
                              (cons 'safe-interior
                                    (copy-marker (if region (1+ from) 2) nil))))
               (enable-character-translation t)
               (standard-translation-table-for-decode
                (dispfix--make-tbl '((?a . (([?a ?b] . ?Z)))))))
          (setq-local neomacs-mule20145-hook-events nil)
          (add-hook 'after-change-functions #'neomacs-mule20145-unibyte-after-change nil t)
          (setq buffer-undo-list nil)
          (let* ((result (condition-case err
                             (list 'ok
                                   (if region
                                       (decode-coding-region from old-end 'emacs-mule-unix)
                                     (decode-coding-string source 'emacs-mule-unix nil (current-buffer))))
                           (error (list 'error err))))
                 (text (buffer-substring (point-min) (point-max))))
            (list (if region 'region 'buffer) suffix
                  (list 'origin origin 'point (point))
                  (multibyte-string-p text) result (string-to-list text)
                  (dispfix--props text)
                  (mapcar (lambda (entry)
                            (list (car entry) (marker-position (cdr entry))
                                  (marker-insertion-type (cdr entry))))
                          markers)
                  (neomacs-mule20145-unibyte-undo buffer-undo-list markers)
                  (nreverse neomacs-mule20145-hook-events))))))))
(list (neomacs-mule20145-unibyte-state t "SUFFIX")
      (neomacs-mule20145-unibyte-state t "")
      (neomacs-mule20145-unibyte-state nil "SUFFIX")
      (neomacs-mule20145-unibyte-state nil "")))"###,
        expect![[
            r###""OK ((region \"SUFFIX\" (origin 14 point 13) nil (ok 2) (80 82 69 90 195 169 83 85 70 70 73 88) ((5 6 (charset latin-iso8859-1))) ((from-nil 4 nil) (from-t 4 t) (to-nil 7 nil) (to-t 7 t) (safe-interior 4 nil)) ((4 . 6) ((text nil (97 98 129 233)) . 4) ((marker from-t) . 4) ((marker to-nil) . -4) ((marker safe-interior) . -1)) ((4 6 4))) (region \"\" (origin 8 point 7) nil (ok 2) (80 82 69 90 195 169) ((5 6 (charset latin-iso8859-1))) ((from-nil 4 nil) (from-t 4 t) (to-nil 7 nil) (to-t 7 t) (safe-interior 4 nil)) ((4 . 6) ((text nil (97 98 129 233)) . 4) ((marker from-t) . 4) ((marker to-nil) . -4) ((marker safe-interior) . -1)) ((4 6 4))) (buffer \"SUFFIX\" (origin 4 point 4) nil (ok 2) (80 82 69 90 195 169 83 85 70 70 73 88) ((5 6 (charset latin-iso8859-1))) ((from-nil 4 nil) (from-t 7 t) (to-nil 13 nil) (to-t 13 t) (safe-interior 2 nil)) ((4 . 6)) ((4 6 0))) (buffer \"\" (origin 4 point 4) nil (ok 2) (80 82 69 90 195 169) ((5 6 (charset latin-iso8859-1))) ((from-nil 4 nil) (from-t 7 t) (to-nil 4 nil) (to-t 7 t) (safe-interior 2 nil)) ((4 . 6)) ((4 6 0))))""###
        ]],
    );
}
