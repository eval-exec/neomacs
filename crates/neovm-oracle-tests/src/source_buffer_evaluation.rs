//! Oracle parity for GNU's `readevalloop` over a buffer: loading a source file,
//! `eval-buffer` and `eval-region` (emacs-31.1,
//! a360712c9d272d950d8d8255ef74570f7e90b7d9).

use crate::common::assert_oracle_parity_expect;

/// `(p NAME BODY...)` records the value or the error of BODY, and what the
/// evaluated text passed to `l`, with the temporary directory as `DIR/`.
const PRELUDE: &str = r##"(require 'cl-lib)
(defvar out nil)
(defvar log nil)
(defvar dir (file-name-as-directory (make-temp-file "neovm-oracle-source-" t)))
(defun l (x) (push x log) x)
(defun clean (x) (string-replace dir "DIR/" (string-replace (file-truename dir) "DIR/" (format "%S" x))))
(defmacro p (name &rest body)
  `(progn (setq log nil)
     (let ((r (condition-case e (progn ,@body) ((error quit) (list 'ERR e)))))
       (push (format "%s: %s | %s" ,name (clean r) (clean (reverse log))) out))))
(defun hist (f) (assoc (expand-file-name f dir) load-history))
(defmacro with-src (text &rest body) `(with-temp-buffer (insert ,text) (goto-char 3) ,@body))
(defun st () (list (point) (bufferp standard-input) standard-output load-in-progress (length eval-buffer-list) current-load-list lexical-binding load-file-name))
(defun file (name text) (let ((f (expand-file-name name dir))) (write-region text nil f nil 0) f))
"##;

fn probe(cases: &str) -> String {
    format!(
        "(progn {PRELUDE}\n(unwind-protect (progn {cases}) (delete-directory dir t))\n(nreverse out))"
    )
}

/// A source file is loaded by reading the live buffer: its forms see point and
/// `standard-input` there, and can move point, edit the text or kill the buffer
/// (src/lread.c:2160-2358).
#[test]
fn oracle_a_loaded_source_buffer_is_read_live() {
    let form = probe(
        r##"(p "load" (load (file "a.el" ";;; -*- lexical-binding: t -*-\n(l (st))\n(defvar ebx 1)\n(l (st)) (l (read)) (skipped form)\n(defun ebf ())\n(l (st))") nil t))
(p "load-hist" (hist "a.el"))
(p "load-goto" (load (file "b.el" ";;; -*- lexical-binding: t -*-\n(l 1)\n(with-current-buffer (car eval-buffer-list) (search-forward \"MARK\"))\n(l 2) (l 3)\n;MARK\n(l 4)\n") nil t))
(p "load-edit" (load (file "c.el" ";;; -*- lexical-binding: t -*-\n(l 1)\n(with-current-buffer (car eval-buffer-list) (save-excursion (goto-char (point-max)) (insert \"(l 'added)\")))\n(l 2)\n") nil t))
(p "load-kill" (load (file "d.el" ";;; -*- lexical-binding: t -*-\n(l 1)\n(kill-buffer (car eval-buffer-list))\n(l 2)\n") nil t))
(p "load-eof" (load (file "e.el" ";;; -*- lexical-binding: t -*-\n(l 1)\n(l 2") nil t))
(p "load-paren" (load (file "f.el" ";;; -*- lexical-binding: t -*-\n(l 1)\n)\n(l 2)") nil t))
(p "load-short" (load (file "g.el" ";;; -*- lexical-binding: t -*-\n(l 'zz-a)\n(setq read-symbol-shorthands '((\"zz-\" . \"long-\")))\n(l 'zz-b)\n;; Local Variables:\n;; read-symbol-shorthands: ((\"yy-\" . \"yong-\"))\n;; End:\n") nil t))
(p "load-dyn" (load (file "h.el" ";;; -*- lexical-binding: nil -*-\n(let ((zq 1)) (l (boundp 'zq)))(l (st))\n") nil t))
(p "load-lexchange" (load (file "i.el" ";;; -*- lexical-binding: t -*-\n(setq lexical-binding nil)\n(let ((zq 1)) (l (boundp 'zq)))\n") nil t))
(p "load-dynvars" (load (file "j.el" ";;; -*- lexical-binding: t -*-\n(defvar zdyn)\n(l macroexp--dynvars)\n(let ((zdyn 1)) (l (boundp 'zdyn)))\n") nil t) (l macroexp--dynvars))
(p "load-readfn" (let ((load-read-function (lambda (&optional s) (l (list 'rf (bufferp s) (with-current-buffer s (point)))) (read s)))) (load (file "k.el" ";;; -*- lexical-binding: t -*-\n;c\n (l 1) ; x\n(l 2)\n ;end\n") nil t)))
(p "load-readsym" (cl-letf (((symbol-function 'read) (let ((o (symbol-function 'read))) (lambda (&optional s) (l 'read) (funcall o s))))) (load (file "k2.el" ";;; -*- lexical-binding: t -*-\n(l 1)\n") nil t)))
(p "load-nested" (file "n2.el" ";;; -*- lexical-binding: nil -*-\n(defvar ebn2)(l (st))\n") (load (file "n1.el" ";;; -*- lexical-binding: t -*-\n(defvar ebn1 1)\n(load (expand-file-name \"n2.el\" dir) nil t)\n(l (st))\n") nil t) (list (hist "n1.el") (hist "n2.el")))"##,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (\"load: t | ((1 t nil t 1 (\\\"DIR/a.el\\\" ebx (defun . ebf)) t \\\"DIR/a.el\\\") (1 t nil t 1 (ebx (defun . ebf)) t \\\"DIR/a.el\\\") (skipped form) (1 t nil t 1 ((defun . ebf)) t \\\"DIR/a.el\\\"))\" \"load-hist: (\\\"DIR/a.el\\\" ebx (defun . ebf)) | nil\" \"load-goto: t | (1 4)\" \"load-edit: t | (1 2 added)\" \"load-kill: (ERR (error \\\"Reading from killed buffer\\\")) | (1)\" \"load-eof: (ERR (end-of-file #<killed buffer>)) | (1)\" \"load-paren: (ERR (invalid-read-syntax \\\")\\\" 3 1)) | (1)\" \"load-short: t | (zz-a long-b)\" \"load-dyn: t | (t (1 t nil t 1 (\\\"DIR/h.el\\\") nil \\\"DIR/h.el\\\"))\" \"load-lexchange: t | (nil)\" \"load-dynvars: nil | ((zdyn) t nil)\" \"load-readfn: t | ((rf t 36) 1 (rf t 46) 2)\" \"load-readsym: t | (read 1)\" \"load-nested: ((\\\"DIR/n1.el\\\" ebn1) (\\\"DIR/n2.el\\\")) | ((1 t nil t 2 (\\\"DIR/n2.el\\\") nil \\\"DIR/n2.el\\\") (1 t nil t 1 (ebn1) t \\\"DIR/n1.el\\\"))\")""#
        ]],
    );
}

/// What a form, or Lisp called in the middle of one, does to the text decides
/// what is read next.
#[test]
fn oracle_the_loop_reads_text_that_changed() {
    let form = probe(
        r##"(p "er-switch" (with-src "(l 1) (set-buffer (get-buffer-create \"zq\")) (l (buffer-name)) (l 2)" (let ((b (current-buffer))) (eval-region 1 (point-max)) (eq b (current-buffer)))))
(p "er-kill" (let ((b (generate-new-buffer "kk"))) (with-current-buffer b (insert "(l 1) (kill-buffer) (l 2)") (eval-region 1 (point-max)))))
(defvar ebn 0)
(p "er-edit3" (with-src "(l 1) (when (< (setq ebn (1+ ebn)) 3) (save-excursion (goto-char (point-max)) (insert \"(l 9)\"))) (l 2)" (eval-region 1 (point-max))))
(p "form-edit" (setq ebn 0) (with-src "(l 1) (when (< (setq ebn (1+ ebn)) 3) (goto-char (point-min)) (insert \";é\\n\") (l 5)) (l 2)" (eval-buffer) (point)))
(define-hash-table-test 'ebt #'equal (lambda (k) (when (eq k 'edit) (setq k 0) (save-excursion (goto-char (point-max)) (search-backward "OLD") (replace-match "NEW-é"))) (sxhash-equal k)))
(p "mid-form" (with-src "(l '(#s(hash-table test ebt data (edit 1)) OLD)) (l 2)" (eval-buffer) (buffer-string)))
(p "long" (with-src (concat ";" (make-string 600 ?é) "\n(l (length \"" (make-string 1500 ?x) "é" (make-string 700 ?y) "\")) (l (length (symbol-name '" (make-string 1200 ?s) "))) (l (string-bytes (symbol-name 'é" (make-string 600 ?q) ")))" (make-string 900 ?\s) "(l 3) ;" (make-string 2000 ?c)) (goto-char 900) (insert " ") (delete-char -1) (eval-buffer)))"##,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (\"er-switch: nil | (1 \\\"zq\\\" 2)\" \"er-kill: (ERR (error \\\"Reading from killed buffer\\\")) | (1)\" \"er-edit3: nil | (1 2)\" \"form-edit: 9 | (1 5 1 5 1 2)\" \"mid-form: \\\"(l '(#s(hash-table test ebt data (edit 1)) NEW-É)) (l 2)\\\" | ((#s(hash-table test ebt data (edit 1)) NEW-É) 2)\" \"long: nil | (2201 1200 602 3)\")""#
        ]],
    );
}

/// Reading a whole buffer replaces its `load-history` entry, and reading a part
/// adds to it (src/lread.c:2056-2131).
#[test]
fn oracle_load_history_of_buffers_and_regions() {
    let form = probe(
        r##"(p "eb-fn" (with-src "(defvar eb1 1)(l current-load-list)" (eval-buffer nil nil (expand-file-name "x1" dir))) (hist "x1"))
(p "eb-fn-again" (with-src "(defvar eb2 1)" (eval-buffer nil nil (expand-file-name "x1" dir))) (hist "x1"))
(p "eb-fn-narrow" (with-src "(defvar eb3 1)(defvar eb4 1)" (narrow-to-region 1 15) (eval-buffer nil nil (expand-file-name "x1" dir))) (hist "x1"))
(p "eb-fn-narrow-new" (with-src "(defvar eb3 1)(defvar eb4 1)" (narrow-to-region 1 15) (eval-buffer nil nil (expand-file-name "x2" dir))) (hist "x2"))
(p "toplevel" (let ((current-load-list nil)) (with-src "(defvar tl1)(defun tl2 ())" (eval-buffer nil nil (expand-file-name "x7" dir))) (eval '(progn (defvar tl3) (defvar tl4 1) (defconst tl5 1) (defun tl6 ()) (defalias 'tl7 'tl6) (defvaralias 'tl8 'tl4) (provide 'tl9) (require 'tl9)) t) (list current-load-list (progn (setq current-load-list (list "f")) (eval '(progn (require 'tl9) (require 'tl9)) t) current-load-list))))
(p "eb-rel" (with-src "(l current-load-list)" (setq default-directory dir) (eval-buffer nil nil "rel")) (car load-history))
(p "eb-bff" (with-src "(defvar eb5)(l current-load-list)" (setq buffer-file-name (expand-file-name "x3" dir)) (eval-buffer) (set-buffer-modified-p nil) (setq buffer-file-name nil)) (hist "x3"))
(p "eb-nofile" (with-src "(defvar eb6)(l current-load-list)" (eval-buffer)) (car load-history))
(p "er-fn" (with-src "(defvar er5)(l current-load-list)(defvar er6)" (setq buffer-file-name (expand-file-name "x3" dir)) (eval-region 1 34) (set-buffer-modified-p nil) (setq buffer-file-name nil)) (hist "x3"))
(p "er-fn-new" (with-src "(defvar er5)(l current-load-list)(defvar er6)" (setq buffer-file-name (expand-file-name "x4" dir)) (eval-region 1 34) (set-buffer-modified-p nil) (setq buffer-file-name nil)) (hist "x4"))
(p "er-hist-add" (with-src "(defvar hh1)(defvar hh2)" (setq buffer-file-name (expand-file-name "x5" dir)) (eval-buffer) (l (copy-tree (hist "x5"))) (erase-buffer) (insert "(defvar hh3)(defvar hh1)(defvar hh4)") (eval-region 1 (point-max)) (set-buffer-modified-p nil) (setq buffer-file-name nil)) (hist "x5"))
(p "hist-shared" (let ((load-history (list (list (expand-file-name "x6" dir) 'a) (list "other")))) (l load-history) (with-src "(defvar hs1)" (eval-buffer nil nil (expand-file-name "x6" dir))) load-history))"##,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (\"eb-fn: (\\\"DIR/x1\\\" eb1) | ((eb1))\" \"eb-fn-again: (\\\"DIR/x1\\\" eb2) | nil\" \"eb-fn-narrow: (\\\"DIR/x1\\\" eb3 eb2) | nil\" \"eb-fn-narrow-new: (\\\"DIR/x2\\\" eb3) | nil\" \"toplevel: (((provide . tl9) tl8 (defun . tl7) (defun . tl6) tl5 tl4) ((require . tl9) \\\"f\\\")) | nil\" \"eb-rel: (\\\"rel\\\") | ((\\\"rel\\\"))\" \"eb-bff: (\\\"DIR/x3\\\") | ((\\\"DIR/x3\\\"))\" \"eb-nofile: (nil) | ((nil))\" \"er-fn: (\\\"DIR/x3\\\") | ((\\\"DIR/x3\\\"))\" \"er-fn-new: (\\\"DIR/x4\\\") | ((\\\"DIR/x4\\\"))\" \"er-hist-add: (\\\"DIR/x5\\\") | ((\\\"DIR/x5\\\"))\" \"hist-shared: ((\\\"DIR/x6\\\") (\\\"other\\\")) | (((\\\"DIR/x6\\\" a) (\\\"other\\\")))\")""#
        ]],
    );
}

/// `eval-buffer`: PRINTFLAG, FILENAME, the reader function, `#!` lines and
/// errors (src/lread.c:2360-2420).
#[test]
fn oracle_eval_buffer_arguments_and_errors() {
    let form = probe(
        r##"(p "eb" (with-src "(l (st))\n(defvar ebq 1)(l (read)) foo (l (st))" (list (eval-buffer) (point))))
(p "eb-print" (with-src "1 (list 2 \"a\") (princ 'x)" (let ((out nil)) (let ((b (current-buffer))) (with-temp-buffer (let ((o (current-buffer))) (eval-buffer b o) (l (buffer-string))) )) (list (eval-buffer nil (lambda (c) (push c out))) (concat (nreverse out))))))
(p "eb-values" (setq values nil) (with-src "1 (list 2)" (eval-buffer nil #'ignore)) values)
(p "eb-allow" (with-src "(l standard-output)" (eval-buffer nil nil nil nil t) (eval-buffer nil nil nil nil nil)))
(p "eb-badfn" (with-src "(l 1)" (eval-buffer nil nil 5)))
(p "eb-err-point" (with-src "(l 1) (error \"x\") (l 2)" (l (condition-case e (eval-buffer) (error e))) (point)))
(p "eb-other" (with-src "(l (list (point) (buffer-size)))(goto-char 1)(l (point))" (let ((b (current-buffer))) (with-temp-buffer (insert "zzzzzzzz") (l (point)) (eval-buffer b) (l (point)))) (point)))
(p "eb-nosuch" (eval-buffer "no such"))
(p "eb-shebang" (with-src "#!/bin/x\n(l 1)" (eval-buffer)))
(p "eb-deadbuf" (let ((b (generate-new-buffer "zz"))) (kill-buffer b) (eval-buffer b)))
(p "eb-readerfn-changes" (let ((load-read-function 'read)) (with-src "(setq load-read-function (lambda (s) (l 'mine) (read s))) (l 1) (setq load-read-function nil) (l 2)" (eval-buffer))))
(p "eb-readfn-other" (let ((load-read-function (lambda (s) (l (list (eq s (current-buffer)) (point))) (goto-char (point-max)) '(l 'x)))) (with-src "(l 1) (l 2)" (eval-buffer))))
(p "eb-shebang2" (with-src "(l 1)\n#!/bin/x (l 2)\n(l 3)\n#!eof" (eval-buffer)))
(p "eb-eof2" (with-src "(l 1) '" (eval-buffer)))
(p "eb-syntax" (with-src "(l 1)\n  (a . b c) " (l (condition-case e (eval-buffer) (error e))) (point)))
(p "eb-elc" (with-src "(let ((read-symbol-shorthands '((\"a-\" . \"b-\")))) (l read-symbol-shorthands)) (l 'a-x) (push 1 log)" (let ((read-symbol-shorthands '(("a-" . "b-")))) (eval-buffer nil nil (expand-file-name "z.elc" dir)) (l 'mid) (eval-buffer nil nil (expand-file-name "z.el" dir)))))"##,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (\"eb: (nil 3) | ((9 t symbolp nil 1 (nil ebq) nil nil) foo (47 t symbolp nil 1 (ebq) nil nil))\" \"eb-print: (nil \\\"\\n1\\n\\n(2 \\\\\\\"a\\\\\\\")\\nx\\nx\\n\\\") | (\\\"\\n1\\n\\n(2 \\\\\\\"a\\\\\\\")\\nx\\nx\\n\\\")\" \"eb-values: ((2) 1) | nil\" \"eb-allow: nil | (nil symbolp)\" \"eb-badfn: (ERR (wrong-type-argument stringp 5)) | nil\" \"eb-err-point: 3 | (1 (error \\\"x\\\"))\" \"eb-other: 57 | (9 (9 8) 1 9)\" \"eb-nosuch: (ERR (error \\\"No such buffer\\\")) | nil\" \"eb-shebang: nil | (1)\" \"eb-deadbuf: (ERR (error \\\"Reading from killed buffer\\\")) | nil\" \"eb-readerfn-changes: nil | (mine 1 mine 2)\" \"eb-readfn-other: nil | ((t 1) x)\" \"eb-shebang2: (ERR (end-of-file #<killed buffer>)) | (1 3)\" \"eb-eof2: (ERR (end-of-file #<killed buffer>)) | (1)\" \"eb-syntax: 3 | (1 (invalid-read-syntax \\\"expected )\\\" 2 10))\" \"eb-elc: nil | (((\\\"a-\\\" . \\\"b-\\\")) a-x 1 mid ((\\\"a-\\\" . \\\"b-\\\")) b-x 1)\")""#
        ]],
    );
}

/// `eval-region`: its bounds, PRINTFLAG, READ-FUNCTION and restrictions
/// (src/lread.c:2422-2457).
#[test]
fn oracle_eval_region_bounds_and_read_function() {
    let form = probe(
        r##"(p "er" (with-src "(l (st))\n(defvar erq 1)(l (read)) foo (l (st))\n(l 'out)" (list (eval-region 1 (- (point-max) 8)) (point))))
(p "er-print" (with-src "1 (list 2 \"a\")" (let (out) (eval-region 1 (point-max) (lambda (c) (push c out))) (concat (nreverse out)))))
(p "er-rf" (with-src "(l 1) foo (l 2)" (eval-region 1 (point-max) nil (lambda (s) (l (list 'rf (point) (point-max))) (read s) ''v))))
(p "er-rf-noadv" (with-src "(l 1) foo (l 2)" (let ((n 0)) (eval-region 1 (point-max) nil (lambda (s) (if (> (setq n (1+ n)) 3) (throw 'q 1)) (l n) nil)))))
(p "er-rf-end" (with-src "(l 1) foo (l 2)" (eval-region 1 (point-max) nil (lambda (s) (goto-char (point-max)) '(l 'last)))))
(p "er-empty" (with-src "(l 1)" (list (eval-region 1 1) (eval-region 5 3))))
(p "er-rev" (with-src "(l 1) (l 2)" (eval-region (point-max) 1)))
(p "er-bad" (with-src "(l 1) (l 2)" (list (condition-case e (eval-region 'a 1) (error e)) (condition-case e (eval-region 1 'a) (error e)) (condition-case e (eval-region 1 100) (error e)) (condition-case e (eval-region 0 5) (error e)))))
(p "er-cut" (with-src "(l 1) (l 2)" (eval-region 1 10)))
(p "er-marker" (with-src "(l 1) (l 2) (l 3)" (eval-region (copy-marker 7) (copy-marker 12))))
(p "er-label" (with-src "(l 1) (l 2) (l 3)" (with-restriction 1 12 :label 'x (eval-region 1 12) (list (point-min) (point-max)))))
(p "er-shebang" (with-src "#!/bin/x\n(l 1)" (goto-char 1) (list (eval-region 1 (point-max)))))
(p "er-nil" (with-src "(l 1) (l 2) (l 3)" (goto-char 7) (list (eval-region nil 9) (point))))
(p "er-endnil" (with-src "(l 1) (l 2) (l 3)" (narrow-to-region 1 12) (list (eval-region 7 nil) (point))))"##,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (\"er: (ERR (void-variable foo)) | ((3 t symbolp nil 1 (nil) nil nil) (st))\" \"er-print: \\\"\\n1\\n\\n(2 \\\\\\\"a\\\\\\\")\\n\\\" | nil\" \"er-rf: nil | ((rf 1 16) (rf 7 16) (rf 11 16))\" \"er-rf-noadv: (ERR (no-catch q 1)) | (1 2 3)\" \"er-rf-end: nil | (last)\" \"er-empty: (nil nil) | nil\" \"er-rev: nil | nil\" \"er-bad: ((wrong-type-argument integer-or-marker-p a) (wrong-type-argument integer-or-marker-p a) (args-out-of-range 1 100) (end-of-file #<killed buffer>)) | nil\" \"er-cut: (ERR (end-of-file #<killed buffer>)) | (1)\" \"er-marker: nil | (2)\" \"er-label: (1 12) | (1 2)\" \"er-shebang: (nil) | (1)\" \"er-nil: (nil 18) | (2 3)\" \"er-endnil: (nil 3) | (2)\")""#
        ]],
    );
}
