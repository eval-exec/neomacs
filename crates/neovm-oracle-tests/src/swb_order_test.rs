//! swb order r2: GNU `set_window_buffer` installs the buffer and runs its
//! bookkeeping before the fallible fringe / scroll-bar setters, and applies
//! margins LAST (src/window.c:4347-4411, 4473). The reviewer's batch probe
//! (tmp/v10x/integ-inbox/swb-order-REVIEW-62f86a5847.md).

use crate::common::{assert_oracle_parity_expect, return_if_neovm_enable_oracle_proptest_not_set};

#[test]
fn oracle_set_window_buffer_chrome_order_matches_gnu_batch() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
;;; swb-order review probe.  -*- lexical-binding: t -*-
(defvar swb-res nil)
(defvar swb-orig nil)
(defmacro swb-row (tag &rest body)
  `(push (cons ',tag (condition-case err (progn ,@body) (error (list 'ERR err)))) swb-res))

(defun swb-state (w b)
  (list :win (buffer-name (window-buffer w))
        :cur (buffer-name (current-buffer))
        :fr (window-fringes w)
        :sb (window-scroll-bars w)
        :mg (window-margins w)
        :ded (window-dedicated-p w)
        :cnt (buffer-local-value 'buffer-display-count b)
        :time (and (buffer-local-value 'buffer-display-time b) t)
        :pt (window-point w)))

(defun swb-case (tag locals &optional pre keep)
  "Fresh buffer TAG with LOCALS; PRE runs on the window first."
  (let* ((w (selected-window))
         (name (format "swb-%s" tag))
         (b (progn (when (get-buffer name) (kill-buffer name))
                   (get-buffer-create name))))
    (with-current-buffer b
      (insert "abcdefghij\n")
      (goto-char 4)
      (dolist (kv locals)
        (condition-case err (set (make-local-variable (car kv)) (cdr kv))
          (error (push (cons (intern (format "%s-SETERR" tag)) (list (car kv) err)) swb-res)))))
    (when pre (funcall pre w))
    (let ((r (condition-case err (list 'OK (set-window-buffer w b keep))
               (error (list 'ERR err)))))
      (push (cons tag (list r (swb-state w b))) swb-res))
    ;; Marker tracking of window-point after the call.
    (with-current-buffer b (save-excursion (goto-char 1) (insert "XX")))
    (push (cons (intern (format "%s-pt-after-insert" tag))
                (list (window-point w) (window-start w)))
          swb-res)
    (set-window-dedicated-p w nil)
    (set-window-buffer w swb-orig)
    (push (cons (intern (format "%s-restored" tag))
                (list (buffer-name (window-buffer w)) (window-fringes w)
                      (window-scroll-bars w) (window-margins w)))
          swb-res)))

(defun swb-run ()
  (let ((w (selected-window)))
    (setq swb-orig (window-buffer w))
    (swb-row env (list (display-graphic-p) (window-fringes w) (window-scroll-bars w)
                       (window-margins w) (buffer-name (current-buffer))))
    (swb-case 'vbogus '((vertical-scroll-bar . bogus)))
    (swb-case 'hbogus '((horizontal-scroll-bar . bogus)))
    (swb-case 'h0-hbogus '((horizontal-scroll-bar . bogus) (scroll-bar-height . 0)))
    (swb-case 'w0-vbogus '((vertical-scroll-bar . bogus) (scroll-bar-width . 0)))
    (swb-case 'w20left-hbogus '((vertical-scroll-bar . left) (scroll-bar-width . 20)
                                (horizontal-scroll-bar . bogus)))
    (swb-case 'fneg '((left-fringe-width . -5)))
    (swb-case 'rfneg '((right-fringe-width . -5)))
    (swb-case 'fstr '((left-fringe-width . "x")))
    (swb-case 'fbig (list (cons 'left-fringe-width (expt 2 70))))
    (swb-case 'wneg '((scroll-bar-width . -5)))
    (swb-case 'hneg '((scroll-bar-height . -5)))
    (swb-case 'fneg-vbogus '((left-fringe-width . -5) (vertical-scroll-bar . bogus)))
    (swb-case 'valid '((left-fringe-width . 3) (right-fringe-width . 5)
                       (fringes-outside-margins . t)
                       (scroll-bar-width . 11) (vertical-scroll-bar . left)
                       (scroll-bar-height . 7) (horizontal-scroll-bar . bottom)
                       (left-margin-width . 2) (right-margin-width . 1)))
    (swb-case 'nils '((left-fringe-width . nil) (right-fringe-width . nil)
                      (scroll-bar-width . nil) (vertical-scroll-bar . nil)
                      (scroll-bar-height . nil) (horizontal-scroll-bar . nil)))
    (swb-case 'fneg-margin '((left-fringe-width . -5) (left-margin-width . 3)))
    (swb-case 'hbogus-margin '((horizontal-scroll-bar . bogus) (left-margin-width . 3)))
    (swb-case 'margin-neg '((left-margin-width . -1)))
    (swb-case 'fneg-side '((left-fringe-width . -5))
              (lambda (w) (set-window-dedicated-p w 'side)))
    (swb-case 'hbogus-side '((horizontal-scroll-bar . bogus))
              (lambda (w) (set-window-dedicated-p w 'side)))
    (swb-case 'keep-hbogus '((horizontal-scroll-bar . bogus) (left-fringe-width . -5)) nil t)
    ;; Shared setters, direct calls.
    (swb-row sws-w0-bogus (list (set-window-scroll-bars w 0 'bogus) (window-scroll-bars w)))
    (set-window-scroll-bars w nil t nil t nil)
    (swb-row sws-h0-bogus (list (set-window-scroll-bars w 20 'left 0 'bogus) (window-scroll-bars w)))
    (set-window-scroll-bars w nil t nil t nil)
    (swb-row sws-vbogus (set-window-scroll-bars w 20 'bogus))
    (swb-row sws-hbogus (set-window-scroll-bars w 20 'left 10 'bogus))
    (swb-row sws-after-hbogus (window-scroll-bars w))
    (set-window-scroll-bars w nil t nil t nil)
    (swb-row sws-wneg (set-window-scroll-bars w -5 'left))
    (swb-row sws-wbig (set-window-scroll-bars w (expt 2 70) 'left))
    (swb-row swf-neg (set-window-fringes w -5))
    (swb-row swf-str (set-window-fringes w "x"))
    (swb-row swf-big (set-window-fringes w (expt 2 70)))
    (swb-row swf-ok (list (set-window-fringes w 3 5) (window-fringes w)))
    (set-window-fringes w nil nil)
    ;; Weak dedication is cleared before `record-window-buffer' runs the
    ;; buffer-list-update hook (GNU `Fset_window_buffer', window.c:4473-4475).
    ;; The second row keeps that order across a chrome error.
    (let* ((q-a (get-buffer-create "q-a"))
           (q-b (get-buffer-create "q-b"))
           (q-bad (get-buffer-create "q-bad")))
      (with-current-buffer q-bad (setq-local left-margin-width -1))
      (set-window-buffer w q-a)
      (set-window-dedicated-p w 'side)
      (let ((q-log nil))
        (let ((buffer-list-update-hook
               (list (lambda ()
                       (push (list 'blu (window-dedicated-p w)
                                   (buffer-name (window-buffer w)))
                             q-log)))))
          (swb-row blu (list (set-window-buffer w q-b) (nreverse q-log)
                             (window-dedicated-p w)))
          (setq q-log nil)
        (set-window-dedicated-p w 'side)
        (swb-row blu-bad
                 (list (condition-case e (set-window-buffer w q-bad) (error e))
                       (nreverse q-log)
                       (window-dedicated-p w)
                       (buffer-name (window-buffer w))
                       (mapcar (lambda (e) (buffer-name (car e)))
                               (window-prev-buffers w)))))
        (set-window-dedicated-p w nil)
        (set-window-buffer w swb-orig)))
    (swb-row end (list (buffer-name (window-buffer w)) (buffer-name (current-buffer))))
    (let ((print-length nil) (print-level nil))
      (nreverse swb-res))))

  (swb-run))
"#;
    let expected = expect_test::expect![[
        r#""OK ((env nil (0 0 nil nil) (nil 0 t nil 0 t nil) (nil) \"*scratch*\") (vbogus-SETERR vertical-scroll-bar (error \"One of nil, t, left or right should be specified\" bogus)) (vbogus (OK nil) (:win \"swb-vbogus\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (vbogus-pt-after-insert 6 1) (vbogus-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (hbogus (OK nil) (:win \"swb-hbogus\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (hbogus-pt-after-insert 6 1) (hbogus-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (h0-hbogus (OK nil) (:win \"swb-h0-hbogus\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (h0-hbogus-pt-after-insert 6 1) (h0-hbogus-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (w0-vbogus-SETERR vertical-scroll-bar (error \"One of nil, t, left or right should be specified\" bogus)) (w0-vbogus (OK nil) (:win \"swb-w0-vbogus\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (w0-vbogus-pt-after-insert 6 1) (w0-vbogus-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (w20left-hbogus (OK nil) (:win \"swb-w20left-hbogus\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (w20left-hbogus-pt-after-insert 6 1) (w20left-hbogus-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (fneg (OK nil) (:win \"swb-fneg\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (fneg-pt-after-insert 6 1) (fneg-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (rfneg (OK nil) (:win \"swb-rfneg\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (rfneg-pt-after-insert 6 1) (rfneg-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (fstr-SETERR left-fringe-width (wrong-type-argument integerp \"x\")) (fstr (OK nil) (:win \"swb-fstr\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (fstr-pt-after-insert 6 1) (fstr-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (fbig (OK nil) (:win \"swb-fbig\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (fbig-pt-after-insert 6 1) (fbig-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (wneg (OK nil) (:win \"swb-wneg\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (wneg-pt-after-insert 6 1) (wneg-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (hneg (OK nil) (:win \"swb-hneg\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (hneg-pt-after-insert 6 1) (hneg-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (fneg-vbogus-SETERR vertical-scroll-bar (error \"One of nil, t, left or right should be specified\" bogus)) (fneg-vbogus (OK nil) (:win \"swb-fneg-vbogus\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (fneg-vbogus-pt-after-insert 6 1) (fneg-vbogus-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (valid (OK nil) (:win \"swb-valid\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (2 . 1) :ded nil :cnt 1 :time t :pt 4)) (valid-pt-after-insert 6 1) (valid-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (nils (OK nil) (:win \"swb-nils\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (nils-pt-after-insert 6 1) (nils-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (fneg-margin (OK nil) (:win \"swb-fneg-margin\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (3) :ded nil :cnt 1 :time t :pt 4)) (fneg-margin-pt-after-insert 6 1) (fneg-margin-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (hbogus-margin (OK nil) (:win \"swb-hbogus-margin\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (3) :ded nil :cnt 1 :time t :pt 4)) (hbogus-margin-pt-after-insert 6 1) (hbogus-margin-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (margin-neg (ERR (args-out-of-range -1 0 2147483647)) (:win \"swb-margin-neg\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (margin-neg-pt-after-insert 6 1) (margin-neg-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (fneg-side (OK nil) (:win \"swb-fneg-side\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (fneg-side-pt-after-insert 6 1) (fneg-side-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (hbogus-side (OK nil) (:win \"swb-hbogus-side\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (hbogus-side-pt-after-insert 6 1) (hbogus-side-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (keep-hbogus (OK nil) (:win \"swb-keep-hbogus\" :cur \"*scratch*\" :fr (0 0 nil nil) :sb (nil 0 t nil 0 t nil) :mg (nil) :ded nil :cnt 1 :time t :pt 4)) (keep-hbogus-pt-after-insert 6 1) (keep-hbogus-restored \"*scratch*\" (0 0 nil nil) (nil 0 t nil 0 t nil) (nil)) (sws-w0-bogus nil (nil 0 t nil 0 t nil)) (sws-h0-bogus nil (nil 0 t nil 0 t nil)) (sws-vbogus) (sws-hbogus) (sws-after-hbogus nil 0 t nil 0 t nil) (sws-wneg) (sws-wbig) (swf-neg) (swf-str) (swf-big) (swf-ok nil (0 0 nil nil)) (blu nil ((blu nil \"q-a\")) nil) (blu-bad (args-out-of-range -1 0 2147483647) ((blu nil \"q-b\")) nil \"q-bad\" (\"q-b\" \"q-a\" \"*scratch*\" \"swb-keep-hbogus\" \"swb-hbogus-side\" \"swb-fneg-side\" \"swb-margin-neg\" \"swb-hbogus-margin\" \"swb-fneg-margin\" \"swb-nils\" \"swb-valid\" \"swb-fneg-vbogus\" \"swb-hneg\" \"swb-wneg\" \"swb-fbig\" \"swb-fstr\" \"swb-rfneg\" \"swb-fneg\" \"swb-w20left-hbogus\" \"swb-w0-vbogus\" \"swb-h0-hbogus\" \"swb-hbogus\" \"swb-vbogus\")) (end \"*scratch*\" \"*scratch*\"))""#
    ]];
    assert_oracle_parity_expect(form, expected);
}
