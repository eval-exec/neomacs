//! Issue #1272: `next-window`, `previous-window`, `window-list-1`, and
//! `window-list` must honor `MINIBUF` (`nil`, `t`, non-nil non-`t`) and
//! `ALL-FRAMES` (`nil`, `t`, `'visible`, `0`, frame, other), including active
//! vs inactive minibuffers and error conditions.

use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn next_previous_window_minibuf_and_all_frames_inactive_and_active() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(let* ((f1 (selected-frame))
       (w1 (selected-window))
       (w2 (split-window w1))
       (m1 (minibuffer-window f1))
       (tag (lambda (w)
              (cond ((eq w w1) 'w1)
                    ((eq w w2) 'w2)
                    ((eq w m1) 'm1)
                    (t 'other))))
       (probe (lambda ()
                (let (out)
                  (dolist (fn '(next-window previous-window))
                    (dolist (minibuf '(nil t nomini))
                      (dolist (all (list nil t 'visible 0 f1 'other))
                        (push
                         (list fn minibuf (if (framep all) 'f1 all)
                               (mapcar (lambda (start)
                                         (funcall tag (funcall fn start minibuf all)))
                                       (list w1 w2 m1)))
                         out))))
                  (nreverse out))))
       (inactive (funcall probe))
       (active nil)
       (wl-inactive (list (mapcar tag (window-list f1 nil w1))
                          (mapcar tag (window-list f1 t w1))
                          (mapcar tag (window-list f1 'nomini w1))
                          (mapcar tag (window-list-1 m1 nil nil))
                          (mapcar tag (window-list-1 m1 t nil))
                          (mapcar tag (window-list-1 m1 'nomini nil))))
       (wl-active nil))
  (let ((executing-kbd-macro t))
    (catch 'issue1272-done
      (minibuffer-with-setup-hook
          (lambda ()
            (setq active (funcall probe))
            (setq wl-active
                  (list (mapcar tag (window-list f1 nil w1))
                        (mapcar tag (window-list f1 t w1))
                        (mapcar tag (window-list f1 'nomini w1))
                        (mapcar tag (window-list-1 m1 nil nil))
                        (mapcar tag (window-list-1 m1 t nil))
                        (mapcar tag (window-list-1 m1 'nomini nil))))
            (throw 'issue1272-done nil))
        (read-from-minibuffer "p: "))))
  (delete-window w2)
  (list
   (equal inactive active)
   (list (funcall tag (next-window w1 nil nil))
         (funcall tag (next-window w1 t nil))
         (funcall tag (previous-window w1 nil nil))
         (funcall tag (previous-window w1 t nil)))
   inactive
   active
   wl-inactive
   wl-active))
"#,
        expect_test::expect![[
            r#""OK (nil (w1 m1 w1 m1) ((next-window nil nil (w2 w1 w1)) (next-window nil t (w2 w1 w1)) (next-window nil visible (w2 w1 w1)) (next-window nil 0 (w2 w1 w1)) (next-window nil f1 (w2 w1 w1)) (next-window nil other (w2 w1 w1)) (next-window t nil (w2 m1 w1)) (next-window t t (w2 m1 w1)) (next-window t visible (w2 m1 w1)) (next-window t 0 (w2 m1 w1)) (next-window t f1 (w2 m1 w1)) (next-window t other (w2 m1 w1)) (next-window nomini nil (w2 w1 w1)) (next-window nomini t (w2 w1 w1)) (next-window nomini visible (w2 w1 w1)) (next-window nomini 0 (w2 w1 w1)) (next-window nomini f1 (w2 w1 w1)) (next-window nomini other (w2 w1 w1)) (previous-window nil nil (w2 w1 w2)) (previous-window nil t (w2 w1 w2)) (previous-window nil visible (w2 w1 w2)) (previous-window nil 0 (w2 w1 w2)) (previous-window nil f1 (w2 w1 w2)) (previous-window nil other (w2 w1 w2)) (previous-window t nil (m1 w1 w2)) (previous-window t t (m1 w1 w2)) (previous-window t visible (m1 w1 w2)) (previous-window t 0 (m1 w1 w2)) (previous-window t f1 (m1 w1 w2)) (previous-window t other (m1 w1 w2)) (previous-window nomini nil (w2 w1 w2)) (previous-window nomini t (w2 w1 w2)) (previous-window nomini visible (w2 w1 w2)) (previous-window nomini 0 (w2 w1 w2)) (previous-window nomini f1 (w2 w1 w2)) (previous-window nomini other (w2 w1 w2))) ((next-window nil nil (w2 m1 w1)) (next-window nil t (w2 m1 w1)) (next-window nil visible (w2 m1 w1)) (next-window nil 0 (w2 m1 w1)) (next-window nil f1 (w2 m1 w1)) (next-window nil other (w2 m1 w1)) (next-window t nil (w2 m1 w1)) (next-window t t (w2 m1 w1)) (next-window t visible (w2 m1 w1)) (next-window t 0 (w2 m1 w1)) (next-window t f1 (w2 m1 w1)) (next-window t other (w2 m1 w1)) (next-window nomini nil (w2 w1 w1)) (next-window nomini t (w2 w1 w1)) (next-window nomini visible (w2 w1 w1)) (next-window nomini 0 (w2 w1 w1)) (next-window nomini f1 (w2 w1 w1)) (next-window nomini other (w2 w1 w1)) (previous-window nil nil (m1 w1 w2)) (previous-window nil t (m1 w1 w2)) (previous-window nil visible (m1 w1 w2)) (previous-window nil 0 (m1 w1 w2)) (previous-window nil f1 (m1 w1 w2)) (previous-window nil other (m1 w1 w2)) (previous-window t nil (m1 w1 w2)) (previous-window t t (m1 w1 w2)) (previous-window t visible (m1 w1 w2)) (previous-window t 0 (m1 w1 w2)) (previous-window t f1 (m1 w1 w2)) (previous-window t other (m1 w1 w2)) (previous-window nomini nil (w2 w1 w2)) (previous-window nomini t (w2 w1 w2)) (previous-window nomini visible (w2 w1 w2)) (previous-window nomini 0 (w2 w1 w2)) (previous-window nomini f1 (w2 w1 w2)) (previous-window nomini other (w2 w1 w2))) ((w1 w2) (w1 w2 m1) (w1 w2) (w1 w2) (m1 w1 w2) (w1 w2)) ((w1 w2 m1) (w1 w2 m1) (w1 w2) (m1 w1 w2) (m1 w1 w2) (w1 w2)))""#
        ]],
    );
}

#[test]
fn next_previous_window_error_conditions_and_buffer_swap_match_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(let* ((w1 (selected-window))
       (w2 (split-window w1))
       (parent (window-parent w1))
       (m1 (minibuffer-window))
       (omitted (progn
                  (select-window w1)
                  (list (eq (next-window) w2)
                        (eq (previous-window) w2)
                        (equal (window-list-1) (list w1 w2)))))
       (parent-err (list (condition-case e (next-window parent)
                           (error (list (car e) (cadr e) (windowp (caddr e)))))
                         (condition-case e (previous-window parent)
                           (error (list (car e) (cadr e) (windowp (caddr e)))))))
       (swap-results nil))
  ;; Switching the active minibuffer window to a non-minibuffer buffer or to
  ;; ` *Minibuf-0*' makes GNU `this_minibuffer_depth' return 0, so MINIBUF=nil
  ;; must exclude it without blanking the frame's ordinary windows.
  (let ((executing-kbd-macro t)
        (zero-buf (window-buffer m1)))
    (catch 'issue1272-swap
      (minibuffer-with-setup-hook
          (lambda ()
            (let ((orig (window-buffer m1)))
              (set-window-buffer m1 (get-buffer-create "*scratch*"))
              (let ((on-scratch (list (eq (next-window w2 nil nil) w1)
                                      (equal (window-list-1 w1 nil nil) (list w1 w2)))))
                (set-window-buffer m1 zero-buf)
                (let ((on-zero (list (eq (next-window w2 nil nil) w1)
                                     (equal (window-list-1 w1 nil nil) (list w1 w2)))))
                  (set-window-buffer m1 orig)
                  (setq swap-results (list on-scratch on-zero)))))
            (throw 'issue1272-swap nil))
        (read-from-minibuffer "p: "))))
  (delete-window w2)
  (list
   omitted
   parent-err
   swap-results
   (condition-case e (next-window 42) (error (list (car e) (cadr e) (caddr e))))
   (condition-case e (previous-window 42) (error (list (car e) (cadr e) (caddr e))))
   (condition-case e (next-window w2) (error (list (car e) (cadr e) (windowp (caddr e)))))
   (condition-case e (previous-window w2) (error (list (car e) (cadr e) (windowp (caddr e)))))))
"#,
        expect_test::expect![[
            r#""OK ((t t t) ((wrong-type-argument window-live-p t) (wrong-type-argument window-live-p t)) ((t t) (t t)) (wrong-type-argument window-live-p 42) (wrong-type-argument window-live-p 42) (wrong-type-argument window-live-p t) (wrong-type-argument window-live-p t))""#
        ]],
    );
}
