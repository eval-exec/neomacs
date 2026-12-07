;;; clear-face-cache-font-survival.el --- GNU oracle for GH #840 Wave 2 (W2-1) -*- lexical-binding: t; -*-

;; Verifies GNU Emacs 31.1 `clear-face-cache` semantics (`src/xfaces.c:754-803`,
;; `free_all_realized_faces` `src/xfaces.c:4933`, `clear_font_cache` `src/font.c:4554`):
;;   1. Opened font objects (`font-at`, `face-font`, `font-info`) survive
;;      `(clear-face-cache nil)`, `(clear-face-cache t)`, and >100 shallow calls
;;      crossing `CLEAR_FONT_TABLE_COUNT`.
;;   2. Realized faces are rebuilt after both shallow `(clear-face-cache nil)`
;;      and thorough `(clear-face-cache t)` so `face-remapping-alist` and
;;      `set-face-attribute` changes take effect on redisplay.

(let* ((out-file (or (getenv "NEOMACS_CLEAR_FACE_CACHE_ORACLE_RESULT")
                     (error "NEOMACS_CLEAR_FACE_CACHE_ORACLE_RESULT not set")))
       (buf (get-buffer-create "*clear-face-cache-oracle*")))
  (switch-to-buffer buf)
  (erase-buffer)
  (insert "alpha beta gamma delta epsilon\n")
  (goto-char (point-min))
  (redisplay t)
  (let* ((fo0 (font-at (point-min)))
         (f0 (face-font 'default))
         (fi0 (font-info f0))
         (foi0 (font-info fo0))
         (w0 (window-body-width nil 'remap))
         ;; Shallow clear-face-cache (nil): keeps opened fonts, rebuilds faces.
         (_ (progn
              (dotimes (_ 10)
                (clear-face-cache nil)
                (redisplay t))))
         (fo1 (font-at (point-min)))
         (f1 (face-font 'default))
         (fi1 (font-info f1))
         (foi0-after-shallow (font-info fo0))
         (w1 (window-body-width nil 'remap))
         ;; Remapping + shallow clear-face-cache + thorough clear-face-cache.
         (_ (progn
              (setq-local face-remapping-alist '((default (:height 1.5))))
              (clear-face-cache nil)
              (redisplay t)))
         (w-remap-shallow (window-body-width nil 'remap))
         (fo-remap (font-at (point-min)))
         (foi-remap (font-info fo-remap))
         (_ (progn
              (clear-face-cache t)
              (redisplay t)))
         (w-remap-thorough (window-body-width nil 'remap))
         (foi0-after-thorough (font-info fo0))
         ;; Face attribute change + shallow clear-face-cache.
         (_ (progn
              (setq-local face-remapping-alist nil)
              (set-face-attribute 'default nil :height 180)
              (clear-face-cache nil)
              (redisplay t)))
         (w-big (window-body-width nil 'remap))
         (fi-big (font-info (face-font 'default)))
         ;; Restore + thorough clear-face-cache + >100 shallow calls (CLEAR_FONT_TABLE_COUNT).
         (_ (progn
              (set-face-attribute 'default nil :height 120)
              (clear-face-cache t)
              (redisplay t)
              (dotimes (_ 105)
                (clear-face-cache nil))
              (redisplay t)))
         (w-restored (window-body-width nil 'remap))
         (fi-restored (font-info (face-font 'default)))
         (foi0-after-105 (font-info fo0)))
    (with-temp-file out-file
      (insert
       (format "fo0_fontp=%S f0_str=%S fi0_vec=%S foi0_vec=%S\n"
               (fontp fo0) (stringp f0) (vectorp fi0) (vectorp foi0))
       (format "shallow_survival fo0_fontp=%S xlfd_eq=%S family_eq=%S size_eq=%S f0_eq_f1=%S fi1_h_eq=%S foi0_h_eq=%S w0_eq_w1=%S\n"
               (fontp fo0)
               (equal (font-xlfd-name fo0) (font-xlfd-name fo1))
               (equal (font-get fo0 :family) (font-get fo1 :family))
               (equal (font-get fo0 :size) (font-get fo1 :size))
               (equal f0 f1)
               (= (aref fi0 3) (aref fi1 3))
               (= (aref foi0 3) (aref foi0-after-shallow 3))
               (= w0 w1))
       (format "remap_rebuild w0_gt_remap=%S remap_shallow_eq_thorough=%S remap_font_taller=%S fo0_survives_thorough=%S\n"
               (> w0 w-remap-shallow)
               (= w-remap-shallow w-remap-thorough)
               (> (aref foi-remap 3) (aref foi0 3))
               (and (fontp fo0) (vectorp foi0-after-thorough)))
       (format "attr_rebuild w0_gt_big=%S fi_big_gt_fi0=%S\n"
               (> w0 w-big)
               (> (aref fi-big 3) (aref fi0 3)))
       (format "post_105_rebuild w_restored_gt_big=%S fi_restored_lt_big=%S fo0_survives_105=%S\n"
               (> w-restored w-big)
               (< (aref fi-restored 3) (aref fi-big 3))
               (and (fontp fo0) (vectorp foi0-after-105))))))
  (kill-emacs 0))
