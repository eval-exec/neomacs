#![cfg(unix)]
//! #937: dead-frame handling across `decode_any_frame` vs `decode_live_frame`
//! primitives and `frameset-save`/`frameset-restore` with `:cleanup-frames t`,
//! verified live on a TTY against attested GNU Emacs 31.1.

use std::time::Duration;

use neomacs_tui_tests::pair::{
    assert_pair_exact_display, boot_pair, eval_expression, eval_expression_one, read_both,
    wait_for_both,
};

#[test]
fn issue_937_dead_frame_primitives_and_frameset_restore_match_gnu_on_tty() {
    let (mut gnu, mut neo) = boot_pair("");
    read_both(&mut gnu, &mut neo, Duration::from_millis(700));

    let script = r##"(progn
      (require 'cl-lib)
      (require 'frameset)
      (let* ((f (make-frame '((name . "F3"))))
             (live (selected-frame))
             (live-geom
              (list (frame-char-height f)
                    (frame-char-width f)
                    (frame-native-width f)
                    (frame-native-height f)
                    (frame-text-cols f)
                    (frame-text-lines f)
                    (frame-total-cols f)
                    (frame-total-lines f)
                    (frame-text-width f)
                    (frame-text-height f)
                    (frame-scroll-bar-width f)
                    (frame-scroll-bar-height f)
                    (frame-fringe-width f)
                    (frame-child-frame-border-width f)
                    (frame-internal-border-width f)
                    (frame-right-divider-width f)
                    (frame-bottom-divider-width f)
                    (tool-bar-pixel-width f)))
             (rows nil))
        (delete-frame f)
        (cl-flet ((probe (label fn)
                    (push (cons label
                                (condition-case err
                                    (list 'ok (funcall fn))
                                  (error
                                   (list 'err (car err)
                                         (if (and (eq (car err) 'wrong-type-argument)
                                                  (consp (cdr err)))
                                             (cadr err)
                                           (cdr err))))))
                          rows)))
          (probe 'framep (lambda () (framep f)))
          (probe 'frame-live-p (lambda () (frame-live-p f)))
          (probe 'window-system (lambda () (window-system f)))
          (probe 'frame-parameters (lambda () (frame-parameters f)))
          (probe 'frame-parameter-name (lambda () (frame-parameter f 'name)))
          (probe 'frame-parameter-last-focus (lambda () (frame-parameter f 'last-focus-update)))
          (probe 'frame-parameter-bad-key (lambda () (frame-parameter f 123)))
          (probe 'dead-geom-matches-live
                 (lambda ()
                   (equal live-geom
                          (list (frame-char-height f)
                                (frame-char-width f)
                                (frame-native-width f)
                                (frame-native-height f)
                                (frame-text-cols f)
                                (frame-text-lines f)
                                (frame-total-cols f)
                                (frame-total-lines f)
                                (frame-text-width f)
                                (frame-text-height f)
                                (frame-scroll-bar-width f)
                                (frame-scroll-bar-height f)
                                (frame-fringe-width f)
                                (frame-child-frame-border-width f)
                                (frame-internal-border-width f)
                                (frame-right-divider-width f)
                                (frame-bottom-divider-width f)
                                (tool-bar-pixel-width f)))))
          (probe 'tab-bar-height (lambda () (tab-bar-height f)))
          (probe 'tab-bar-height-px (lambda () (tab-bar-height f t)))
          (probe 'tool-bar-height (lambda () (tool-bar-height f)))
          (probe 'tool-bar-height-px (lambda () (tool-bar-height f t)))
          (probe 'frame-pointer-visible-p (lambda () (frame-pointer-visible-p f)))
          (probe 'menu-bar-menu-at-x-y (lambda () (menu-bar-menu-at-x-y 0 0 f)))
          (probe 'delete-frame-again (lambda () (delete-frame f)))
          (probe 'buffer-list (lambda () (listp (buffer-list f))))
          (probe 'window-list (lambda () (window-list f)))
          (probe 'window-list-dead-eq
                 (lambda ()
                   (let (a b)
                     (condition-case e (window-list f) (error (setq a (nth 2 e))))
                     (condition-case e (window-list f) (error (setq b (nth 2 e))))
                     (and (windowp a) (eq a b)))))
          (probe 'frame-initial-p (lambda () (frame-initial-p f)))
          (probe 'terminal-live-p (lambda () (terminal-live-p f)))
          (probe 'frame-terminal (lambda () (frame-terminal f)))
          (probe 'terminal-name (lambda () (terminal-name f)))
          (probe 'terminal-parameters (lambda () (terminal-parameters f)))
          (probe 'terminal-parameter (lambda () (terminal-parameter f 'name)))
          (probe 'set-terminal-parameter (lambda () (set-terminal-parameter f 'foo 'bar)))
          (probe 'frame-id (lambda () (frame-id f)))
          (probe 'select-frame (lambda () (select-frame f)))
          (probe 'frame-parent (lambda () (frame-parent f)))
          (probe 'frame-ancestor-p (lambda () (frame-ancestor-p f live)))
          (probe 'frame-root-frame (lambda () (frame-root-frame f)))
          (probe 'next-frame (lambda () (next-frame f)))
          (probe 'previous-frame (lambda () (previous-frame f)))
          (probe 'make-frame-visible (lambda () (make-frame-visible f)))
          (probe 'make-frame-invisible (lambda () (make-frame-invisible f)))
          (probe 'iconify-frame (lambda () (iconify-frame f)))
          (probe 'frame-visible-p (lambda () (frame-visible-p f)))
          (probe 'raise-frame (lambda () (raise-frame f)))
          (probe 'lower-frame (lambda () (lower-frame f)))
          (probe 'frame-focus (lambda () (frame-focus f)))
          (probe 'redirect-frame-focus-dead-target (lambda () (redirect-frame-focus live f)))
          (probe 'modify-frame-parameters (lambda () (modify-frame-parameters f '((name . "X")))))
          (probe 'set-frame-height (lambda () (set-frame-height f 20)))
          (probe 'set-frame-width (lambda () (set-frame-width f 80)))
          (probe 'set-frame-size (lambda () (set-frame-size f 80 20)))
          (probe 'frame-position (lambda () (frame-position f)))
          (probe 'set-frame-position (lambda () (set-frame-position f 0 0)))
          (probe 'frame-window-state-change (lambda () (frame-window-state-change f)))
          (probe 'set-frame-window-state-change (lambda () (set-frame-window-state-change f t)))
          (probe 'frame-scale-factor (lambda () (frame-scale-factor f)))
          (probe 'redraw-frame (lambda () (redraw-frame f)))
          (probe 'frame-root-window (lambda () (frame-root-window f)))
          (probe 'frame-first-window (lambda () (frame-first-window f)))
          (probe 'frame-selected-window (lambda () (frame-selected-window f)))
          (probe 'frame-old-selected-window (lambda () (frame-old-selected-window f)))
          (probe 'set-frame-selected-window (lambda () (set-frame-selected-window f (selected-window))))
          (probe 'minibuffer-window (lambda () (minibuffer-window f)))
          (probe 'posn-at-x-y (lambda () (posn-at-x-y 0 0 f)))
          (probe 'window-at (lambda () (window-at 0 0 f)))
          (probe 'other-buffer (lambda () (other-buffer nil nil f)))
          (probe 'current-window-configuration (lambda () (current-window-configuration f)))
          (probe 'run-window-configuration-change-hook (lambda () (run-window-configuration-change-hook f)))
          (probe 'window-resize-apply (lambda () (window-resize-apply f)))
          (probe 'window-resize-apply-total (lambda () (window-resize-apply-total f)))
          (probe 'frame--face-hash-table (lambda () (frame--face-hash-table f)))
          (probe 'internal-make-lisp-face (lambda () (internal-make-lisp-face 'default f)))
          (probe 'internal-lisp-face-p (lambda () (internal-lisp-face-p 'default f)))
          (probe 'internal-copy-lisp-face (lambda () (internal-copy-lisp-face 'default 'bold f nil)))
          (probe 'internal-set-lisp-face-attribute (lambda () (internal-set-lisp-face-attribute 'default :weight 'bold f)))
          (probe 'internal-get-lisp-face-attribute (lambda () (internal-get-lisp-face-attribute 'default :weight f)))
          (probe 'internal-merge-in-global-face (lambda () (internal-merge-in-global-face 'default f)))
          (probe 'face-font (lambda () (face-font 'default f)))
          (probe 'internal-lisp-face-equal-p (lambda () (internal-lisp-face-equal-p 'default 'default f)))
          (probe 'internal-lisp-face-empty-p (lambda () (internal-lisp-face-empty-p 'default f)))
          (probe 'internal-face-x-get-resource (lambda () (internal-face-x-get-resource "foo" "Bar" f)))
          (probe 'color-distance (lambda () (color-distance "red" "blue" f)))
          (probe 'display-supports-face-attributes-p (lambda () (display-supports-face-attributes-p '(:bold t) f)))
          (probe 'frame-after-make-frame (lambda () (frame-after-make-frame f t)))
          (probe 'frame--set-was-invisible (lambda () (frame--set-was-invisible f t)))
          (probe 'frameset-restore-cleanup
                 (lambda ()
                   (let* ((f1 (make-frame '((name . "FS-A"))))
                          (fs (frameset-save (list f1)))
                          (f2 (make-frame '((name . "FS-B")))))
                     (select-frame f2)
                     (frameset-restore fs :reuse-frames t :cleanup-frames t)
                     (list (length (frame-list))
                           (and (frame-live-p f1) t)
                           (and (frame-live-p f2) t))))))
        (let ((out (get-buffer-create "*dead-frame-937*")))
          (with-current-buffer out
            (erase-buffer)
            (dolist (row (nreverse rows))
              (insert (format "ROW %S\n" row)))
            (insert "DEAD-FRAME-937-DONE\n"))
          (switch-to-buffer out))))"##;

    eval_expression(&mut gnu, &mut neo, script);
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(15), |grid| {
        grid.iter().any(|row| row.contains("DEAD-FRAME-937-DONE"))
    })
    .require();
    assert_pair_exact_display(
        "issue-937-dead-frame-tty-after-frameset-restore",
        &gnu,
        &neo,
    );

    // Read full buffer contents via temp files so long output isn't clipped by screen rows.
    let tmp = std::env::temp_dir();
    let gnu_path = tmp.join(format!("neo-937-tui-gnu-{}.txt", std::process::id()));
    let neo_path = tmp.join(format!("neo-937-tui-neo-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&gnu_path);
    let _ = std::fs::remove_file(&neo_path);

    let dump_gnu = format!(
        "(with-current-buffer \"*dead-frame-937*\" (write-region (point-min) (point-max) {:?} nil 'silent) (message \"DUMPED-937\"))",
        gnu_path.to_string_lossy()
    );
    let dump_neo = format!(
        "(with-current-buffer \"*dead-frame-937*\" (write-region (point-min) (point-max) {:?} nil 'silent) (message \"DUMPED-937\"))",
        neo_path.to_string_lossy()
    );
    eval_expression_one(&mut gnu, &dump_gnu);
    eval_expression_one(&mut neo, &dump_neo);
    wait_for_both(&mut gnu, &mut neo, Duration::from_secs(10), |grid| {
        grid.iter().any(|row| row.contains("DUMPED-937"))
    })
    .require();

    let gnu_rows = std::fs::read_to_string(&gnu_path).expect("gnu 937 output");
    let neo_rows = std::fs::read_to_string(&neo_path).expect("neo 937 output");
    let _ = std::fs::remove_file(&gnu_path);
    let _ = std::fs::remove_file(&neo_path);

    assert!(
        gnu_rows.contains("DEAD-FRAME-937-DONE"),
        "gnu incomplete: {gnu_rows}"
    );
    assert_eq!(
        neo_rows, gnu_rows,
        "TUI dead-frame primitives diverged from GNU Emacs 31.1"
    );
}
