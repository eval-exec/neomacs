//! GH #963: TUI `posn-at-x-y`, `posn-at-point`, `pos-visible-in-window-p`,
//! and `key-binding` over overlay `before-string`, `after-string`, `'display`
//! strings, embedded newlines, and EOB overlay strings (single-line, trailing
//! newline `"X\n"`, and multi-line `"X\nY"`) must match attested GNU Emacs 31.1.
#![cfg(unix)]

use std::time::Duration;

use neomacs_tui_tests::TuiSession;
use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, wait_for_both,
};

#[test]
fn issue_963_overlay_string_posn_and_keymap_match_gnu_on_tui() {
    const PREFIX: &str = "g963=";
    let (mut gnu, mut neo) = boot_pair("");
    eval_expression(
        &mut gnu,
        &mut neo,
        r#"(let ((print-escape-newlines t)
                 (results nil))
             (let ((make-hint
                    (lambda ()
                      (let ((m (make-sparse-keymap)))
                        (define-key m [mouse-1] 'repro-inlay-handler)
                        (propertize
                         (concat (propertize ": " 'font-lock-face 'shadow)
                                 (propertize "MyStruct" 'inlay-location 'sdef))
                         'keymap m)))))
               (dolist (spec '((b before-string) (a after-string) (d display-string)))
                 (let ((tag (car spec))
                       (kind (cadr spec)))
                   (switch-to-buffer (generate-new-buffer (format "*g963-%s*" tag)))
                   (delete-other-windows)
                   (insert "let x = foo();")
                   (let ((hint (funcall make-hint)))
                     (cond
                      ((eq kind 'before-string)
                       (overlay-put (make-overlay 6 6 nil t t) 'before-string hint))
                      ((eq kind 'after-string)
                       (overlay-put (make-overlay 1 6 nil t t) 'after-string hint))
                      ((eq kind 'display-string)
                       (put-text-property 6 7 'display hint)))
                     (goto-char 1)
                     (redisplay t)
                     (let* ((posn (posn-at-x-y 7 0 nil nil))
                            (ps (posn-string posn)))
                       (push (list tag
                                   (posn-point posn)
                                   (posn-actual-col-row posn)
                                   (posn-object-x-y posn)
                                   (car (posn-object-width-height posn))
                                   (and ps (cons (substring-no-properties (car ps)) (cdr ps)))
                                   (and ps (eq (car ps) hint)))
                             results)
                       (push (list tag 'bind
                                   (and ps (get-text-property (cdr ps) 'inlay-location (car ps)))
                                   (key-binding [mouse-1] nil nil posn))
                             results)))))
               ;; Embedded newline "BE\nFO" in before-string at (6 6)
               (switch-to-buffer (generate-new-buffer "*g963-nl*"))
               (delete-other-windows)
               (insert "let x = foo();")
               (let ((s (copy-sequence "BE\nFO")))
                 (overlay-put (make-overlay 6 6 nil t t) 'before-string s)
                 (goto-char 6)
                 (redisplay t)
                 (dolist (probe '((nl-b 5 0) (nl-e0 7 0) (nl-ef 10 0) (nl-f 0 1) (nl-bf 2 1)))
                   (let* ((p (posn-at-x-y (nth 1 probe) (nth 2 probe) nil nil))
                          (ps (posn-string p)))
                     (push (list (nth 0 probe)
                                 (posn-point p)
                                 (posn-actual-col-row p)
                                 (posn-object-x-y p)
                                 (car (posn-object-width-height p))
                                 (and ps (cons (substring-no-properties (car ps)) (cdr ps)))
                                 (and ps (eq (car ps) s)))
                           results)))
                 (let ((pat (posn-at-point 6)))
                   (push (list 'nl-p6 (posn-point pat) (posn-actual-col-row pat) (posn-string pat))
                         results)))
               ;; EOB before-string "EOB"
               (switch-to-buffer (generate-new-buffer "*g963-eob*"))
               (delete-other-windows)
               (insert "abc")
               (let ((s (copy-sequence "EOB")))
                 (overlay-put (make-overlay 4 4 nil t t) 'before-string s)
                 (goto-char 4)
                 (redisplay t)
                 (dolist (probe '((eob-e 3 0) (eob-b 5 0) (eob-p 6 0)))
                   (let* ((p (posn-at-x-y (nth 1 probe) (nth 2 probe) nil nil))
                          (ps (posn-string p)))
                     (push (list (nth 0 probe)
                                 (posn-point p)
                                 (posn-actual-col-row p)
                                 (posn-object-x-y p)
                                 (car (posn-object-width-height p))
                                 (and ps (cons (substring-no-properties (car ps)) (cdr ps)))
                                 (and ps (eq (car ps) s)))
                           results)))
                 (let ((pat (posn-at-point 4)))
                   (push (list 'eob-p4 (posn-point pat) (posn-actual-col-row pat) (posn-string pat))
                         results)))
               ;; MEDIUM 4: EOB after-string "X\n" and "X\nY"
               (dolist (spec '((xnl "X\n" 0 1) (xny "X\nY" 1 1)))
                 (let ((tag (nth 0 spec))
                       (s (copy-sequence (nth 1 spec)))
                       (cx (nth 2 spec))
                       (cy (nth 3 spec)))
                   (switch-to-buffer (generate-new-buffer (format "*g963-%s*" tag)))
                   (delete-other-windows)
                   (insert "abc")
                   (overlay-put (make-overlay 4 4) 'after-string s)
                   (goto-char 4)
                   (redisplay t)
                   (let* ((pvw (pos-visible-in-window-p 4 nil t))
                          (pat (posn-at-point 4))
                          (pxy (posn-at-x-y cx cy nil nil))
                          (ps (and pxy (posn-string pxy))))
                     (push (list tag pvw
                                 (and pat (posn-actual-col-row pat))
                                 (and pat (posn-string pat))
                                 (and pxy (posn-actual-col-row pxy))
                                 (and ps (cons (substring-no-properties (car ps)) (cdr ps))))
                           results)))))
             (switch-to-buffer (generate-new-buffer "*g963-results*"))
             (delete-other-windows)
             (dolist (r (nreverse results))
               (insert (format "g963=%S\n" r)))
             (goto-char (point-min))
             (redisplay t))"#,
    );
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(5), |grid| {
        grid.iter().filter(|row| row.starts_with(PREFIX)).count() == 18
    })
    .require();
    let collect = |session: &TuiSession| {
        session
            .text_grid()
            .into_iter()
            .filter_map(|row| row.trim_end().strip_prefix(PREFIX).map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let oracle = collect(&gnu);
    assert_eq!(oracle.len(), 18, "GNU TUI rows: {oracle:?}");
    let actual = collect(&neo);
    assert_eq!(actual, oracle);
    assert_pair_exact_display("issue-963 overlay string posn and keymap", &gnu, &neo);
}
