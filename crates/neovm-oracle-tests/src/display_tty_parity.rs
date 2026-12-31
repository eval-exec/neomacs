//! Attested GNU 31.1 parity tests for display, face, TTY, scrolling, color,
//! posn, composition string-width, `xw-*` validation, and shared `:stderr`
//! default process sentinel behavior (PR #1528 Batch 10a).

#[test]
fn oracle_display_face_tty_string_width_and_image_cache_parity() {
    let form = r#"
(list
 (internal-make-lisp-face t)
 (internal-make-lisp-face nil)
 (vectorp (internal-lisp-face-p t))
 (vectorp (internal-lisp-face-p nil))
 (tty-suppress-bold-inverse-default-colors t)
 (tty-suppress-bold-inverse-default-colors nil)
 (terminal-parameters)
 (get 'overlay-arrow-position 'last-arrow-position)
 (get 'overlay-arrow-position 'last-arrow-string)
 (string-width (compose-string "e" 0 1 [?e (Br . Bl) ?']))
 (string-width (concat "x" (compose-string "e" 0 1 [?e (Br . Bl) ?']) "y") 1 2)
 (let ((s (copy-sequence "abc")))
   (compose-string-internal s 0 3)
   (list (string-width s 1 3) (string-width s 0 3) (string-width s 1 3)))
 (let ((a (copy-sequence "x"))
       (b (copy-sequence "x")))
   (compose-string-internal a 0 1 "aBb")
   (compose-string-internal b 0 1 [97 66 98])
   (list (string-width a) (string-width b) (string-width b)))
 (let ((old (char-table-range char-width-table ?界)))
   (unwind-protect
       (progn
         (set-char-table-range char-width-table ?界 5)
         (let ((s (copy-sequence "界")))
           (compose-string-internal s 0 1)
           (string-width s)))
     (set-char-table-range char-width-table ?界 old)))
 (let ((s (copy-sequence "a国")))
   (compose-string-internal s 1 2)
   (put-text-property 0 1 'composition (get-text-property 1 'composition s) s)
   (string-width s 1 2))
 (let ((s (copy-sequence "a界")))
   (compose-string-internal s 1 2)
   (put-text-property 0 1 'composition (get-text-property 1 'composition s) s)
   (string-width s 1 2))
 (let ((old (char-table-range char-width-table ?q)))
   (unwind-protect
       (progn
         (set-char-table-range char-width-table ?q 5)
         (let ((s (copy-sequence "q")))
           (compose-string-internal s 0 1)
           (string-width s)))
     (set-char-table-range char-width-table ?q old)))
 (condition-case err (clear-image-cache t) (error err))
 (condition-case err (clear-image-cache "x") (error err))
 (condition-case err (clear-image-cache nil) (error err)))
"#;
    let expect = expect_test::expect![[
        r#""OK ([face unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [face unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] t t t nil ((normal-erase-is-backspace . 0) (keyboard-coding-saved-meta-mode t)) t t 2 2 (2 1 1) (1 1 1) 5 2 5 1 nil nil (error \"Window system frame should be used\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_move_point_visually_scroll_zero_and_posn_below_zv_parity() {
    let form = r#"
(list
 (progn (erase-buffer) (insert "abc") (goto-char 1) (list (move-point-visually 1) (point)))
 (progn (erase-buffer) (insert "abc") (goto-char 2) (list (move-point-visually 1) (point)))
 (progn (erase-buffer) (insert "abc") (goto-char 1) (condition-case err (move-point-visually -1) (error err)))
 (progn (erase-buffer) (insert "abc") (goto-char 4) (condition-case err (move-point-visually 1) (error err)))
 (with-temp-buffer (insert "abc") (goto-char 1) (list (move-point-visually 1) (point)))
 (progn (erase-buffer) (condition-case err (scroll-up 0) (error err)))
 (progn (erase-buffer) (condition-case err (scroll-down 0) (error err)))
 (progn (erase-buffer) (insert "a\nb\n") (goto-char 1) (list (scroll-up 0) (scroll-down 0) (point)))
 (progn (erase-buffer) (posn-at-x-y 1 1)))
"#;
    let expect = expect_test::expect![[
        r#""OK ((2 2) (3 3) (beginning-of-buffer) (end-of-buffer) (2 2) (end-of-buffer) (end-of-buffer) (nil nil 1) (#<window 1 on *scratch*> 1 (1 . 1) 0 nil 1 (1 . 0) nil (1 . 1) (0 . 0)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_tty_empty_color_and_xw_display_validation_parity() {
    let form = r#"
(list
 (color-gray-p "")
 (color-supported-p "")
 (color-distance "" "")
 (color-distance "" "red")
 (color-values "")
 (color-defined-p "")
 (condition-case err (xw-display-color-p (selected-frame)) (error err))
 (condition-case err (xw-display-color-p t) (error err))
 (condition-case err (xw-display-color-p "tty") (error err))
 (condition-case err (xw-color-defined-p "red" t) (error err))
 (condition-case err (xw-color-values "red" t) (error err)))
"#;
    #[cfg(not(windows))]
    let expect = expect_test::expect![[
        r#""OK (t t 0 163834 nil nil (error \"Window system frame should be used\") (wrong-type-argument frame-live-p t) (error \"Display tty can’t be opened\") (wrong-type-argument frame-live-p t) (wrong-type-argument frame-live-p t))""#
    ]];
    #[cfg(windows)]
    let expect = expect_test::expect![[
        r#""OK (t t 0 163834 nil nil (error \"Non-W32 frame used\") (wrong-type-argument frame-live-p t) (error \"Display tty can’t be opened\") (wrong-type-argument frame-live-p t) (wrong-type-argument frame-live-p t))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// The default sentinels of a process and of its stderr both write into the
/// buffer that the two share. Which one runs first is not compared, because it
/// depends on when the child exits. If GNU knows of the exit when it reads the
/// end of the stderr pipe, one `status_notify` (src/process.c) serves both, the
/// newer process first. If not, stderr is served alone.
#[cfg(unix)]
#[test]
fn oracle_make_process_shared_stderr_runs_both_default_sentinels() {
    let form = r#"
(let* ((buf (generate-new-buffer " *hs3*"))
       (p (make-process :name "hs3" :buffer buf :command '("true") :stderr buf))
       (tries 0))
  (with-current-buffer buf
    ;; A process is dead before its sentinel has run.
    (while (and (< (how-many "finished" (point-min)) 2) (< tries 200))
      (setq tries (1+ tries))
      (accept-process-output nil 0.05))
    (list (process-live-p p)
          (sort (split-string (buffer-string) "\n") #'string<))))
"#;
    let expect = expect_test::expect![[
        r#""OK (nil (\"\" \"\" \"\" \"Process hs3 finished\" \"Process hs3 stderr finished\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_composition_width_substring_ctl_arrow_and_live_table() {
    let form = r#"
(list
 ;; 1. Registered Form-B substring retains registered composition width,
 ;;    while a forged unregistered Form-B ID with mismatched length is ignored.
 (let ((s (copy-sequence "国a"))
       (forged (copy-sequence "国")))
   (compose-string-internal s 0 2 [?a])
   (put-text-property 0 1 'composition '(-1 2 [97]) forged)
   (list (string-width s) (string-width (substring s 0 1)) (string-width forged)))
 ;; 2. Control characters respect ctl-arrow; TAB stays 1 and newline stays 0.
 (let ((ctl-arrow nil)
       (s1 (string 1))
       (sn (string ?\n))
       (st (string ?\t)))
   (compose-string-internal s1 0 1)
   (compose-string-internal sn 0 1)
   (compose-string-internal st 0 1)
   (list (string-width s1) (string-width sn) (string-width st)))
 (let ((ctl-arrow t)
       (s2 (string 2)))
   (compose-string-internal s2 0 1)
   (string-width s2))
 ;; 3. find-composition-internal registers with live char-width-table.
 (let ((char-width-table (copy-sequence char-width-table))
       (s (copy-sequence "国")))
   (set-char-table-range char-width-table ?国 5)
   (compose-string-internal s 0 1)
   (let ((detail (find-composition-internal 0 nil s t)))
     (list (nth 5 detail) (string-width s))))
 ;; 4. Buffer current-column registers with live char-width-table and ctl-arrow.
 (with-temp-buffer
   (let ((char-width-table (copy-sequence char-width-table)))
     (set-char-table-range char-width-table ?漢 6)
     (insert "漢")
     (compose-region-internal 1 2)
     (goto-char 2)
     (let ((col (current-column)))
       (list col (nth 5 (find-composition-internal 1 nil nil t)))))))
"#;
    let expect = expect_test::expect![[r#""OK ((1 1 2) (4 0 1) 2 (5 5) (6 6))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
