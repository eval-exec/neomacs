;;; face-fontset-gui-oracle.el --- GNU/Neomacs X11 GUI oracle for `:fontset` face attribute -*- lexical-binding: t; -*-
;;
;; State-gated on `window-setup-hook` -> `(redisplay t)` -> JSON write ->
;; `(kill-emacs 0)` (zero sleeps or timers). Compares GNU Emacs 31.1 and
;; Neomacs on:
;; 1. `:fontset` validation errors (`Invalid fontset name`, `wrong-type-argument
;;    stringp` on `nil` and `'unspecified`), alias canonicalization, and `'reset`.
;; 2. `(face-font FACE FRAME CHAR)` for `default`, a face carrying `:fontset`,
;;    a child face inheriting `:fontset`, ASCII invariance (`?A`), and 4-stage
;;    GNU `fontset_font` priority (`default` specific `?β` beats custom fallback).
;; 3. Buffer `(font-at POS)` for named face, inherited face, anonymous plist
;;    `'(:fontset FS)` (ignored per GNU `merge_face_ref`), and `default`.
;; 4. Measured layout width (`window-text-pixel-size`) for 20x `?α` in `default`
;;    vs the `:fontset` face.

(require 'json)

(setq inhibit-startup-screen t
      initial-scratch-message nil
      native-comp-jit-compilation nil
      native-comp-enable-subr-trampolines nil)
(menu-bar-mode -1)
(tool-bar-mode -1)
(scroll-bar-mode -1)
(blink-cursor-mode -1)
(set-fringe-mode 0)

(defun fs-oracle-font-family (font)
  (cond
   ((fontp font)
    (let ((fam (font-get font :family)))
      (if (symbolp fam) (symbol-name fam) (format "%s" fam))))
   ((stringp font) font)
   (t "nil")))

(defun fs-oracle-run ()
  (let* ((out (getenv "NEOMACS_FACE_FONTSET_ORACLE_JSON"))
         (frame (selected-frame)))
    (make-face 'fs-parent)
    (make-face 'fs-child)
    (let* ((default-fs-value (face-attribute 'default :fontset frame))
           (default-fs-is-string (stringp default-fs-value))
           (err-invalid (condition-case e
                            (set-face-attribute 'fs-parent frame :fontset "no-such-fontset")
                          (error (prin1-to-string e))))
           (err-nil (condition-case e
                        (set-face-attribute 'fs-parent frame :fontset nil)
                      (error (prin1-to-string e))))
           (err-unspec (condition-case e
                           (set-face-attribute 'fs-parent frame :fontset 'unspecified)
                         (error (prin1-to-string e))))
           (fs (create-fontset-from-fontset-spec
                "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-guioracle")))
      (set-fontset-font fs ?α (font-spec :family "DejaVu Serif"))
      (set-fontset-font "fontset-default" ?β (font-spec :family "DejaVu Sans"))
      (set-fontset-font fs nil (font-spec :family "DejaVu Serif"))
      (set-face-attribute 'fs-parent frame :fontset "fontset-guioracle")
      (set-face-attribute 'fs-child frame :inherit 'fs-parent)
      (let* ((alias-stored (face-attribute 'fs-parent :fontset frame))
             (child-raw (prin1-to-string (face-attribute 'fs-child :fontset frame nil)))
             (child-inherited (face-attribute 'fs-child :fontset frame t))
             (ff-default-alpha (face-font 'default frame ?α))
             (ff-parent-alpha (face-font 'fs-parent frame ?α))
             (ff-child-alpha (face-font 'fs-child frame ?α))
             (ff-parent-beta (face-font 'fs-parent frame ?β))
             (ff-parent-ascii (face-font 'fs-parent frame ?A))
             (ff-default-ascii (face-font 'default frame ?A))
             font-at-parent
             font-at-child
             font-at-anon
             font-at-default
             px-default
             px-parent
             after-reset-attr
             after-reset-alpha
             default-override-reverted
             default-override-alpha-matches)
        (with-current-buffer (get-buffer-create "*fs-gui-oracle*")
          (erase-buffer)
          (insert (propertize (make-string 20 ?α) 'face 'default) "\n")
          (insert (propertize (make-string 20 ?α) 'face 'fs-parent) "\n")
          (insert (propertize "α" 'face 'fs-child)
                  (propertize "α" 'face (list :fontset fs))
                  "\n")
          (set-window-buffer (selected-window) (current-buffer))
          (redisplay t)
          (setq font-at-default (fs-oracle-font-family (font-at 1))
                font-at-parent (fs-oracle-font-family (font-at 22))
                font-at-child (fs-oracle-font-family (font-at 43))
                font-at-anon (fs-oracle-font-family (font-at 44))
                px-default (window-text-pixel-size nil 1 21)
                px-parent (window-text-pixel-size nil 22 42)))
        (set-face-attribute 'fs-parent frame :fontset 'reset)
        (setq after-reset-attr (prin1-to-string (face-attribute 'fs-parent :fontset frame))
              after-reset-alpha (face-font 'fs-parent frame ?α))
        ;; GNU `realize_default_face` (`src/xfaces.c:6030`) unconditionally
        ;; overwrites `default`'s `:fontset` slot on redisplay.
        (set-face-attribute 'default frame :fontset fs)
        (redisplay t)
        (setq default-override-reverted
              (equal (face-attribute 'default :fontset frame) default-fs-value)
              default-override-alpha-matches
              (equal (face-font 'default frame ?α) ff-default-alpha))
        (when out
          (with-temp-file out
            (insert
             (json-encode
              (list (cons "default_fs_value" (if (stringp default-fs-value) default-fs-value ""))
                    (cons "default_fs_is_string" (if default-fs-is-string t :json-false))
                    (cons "err_invalid" err-invalid)
                    (cons "err_nil" err-nil)
                    (cons "err_unspec" err-unspec)
                    (cons "alias_stored" alias-stored)
                    (cons "child_raw" child-raw)
                    (cons "child_inherited" child-inherited)
                    (cons "ff_default_alpha" (or ff-default-alpha ""))
                    (cons "ff_parent_alpha" (or ff-parent-alpha ""))
                    (cons "ff_child_alpha" (or ff-child-alpha ""))
                    (cons "ff_parent_beta" (or ff-parent-beta ""))
                    (cons "ff_parent_ascii_matches_default"
                          (if (equal ff-parent-ascii ff-default-ascii) t :json-false))
                    (cons "font_at_default" font-at-default)
                    (cons "font_at_parent" font-at-parent)
                    (cons "font_at_child" font-at-child)
                    (cons "font_at_anon" font-at-anon)
                    (cons "px_default_w" (car px-default))
                    (cons "px_default_h" (cdr px-default))
                    (cons "px_parent_w" (car px-parent))
                    (cons "px_parent_h" (cdr px-parent))
                    (cons "after_reset_attr" after-reset-attr)
                    (cons "after_reset_matches_default"
                          (if (equal after-reset-alpha ff-default-alpha) t :json-false))
                    (cons "default_override_reverted"
                          (if default-override-reverted t :json-false))
                    (cons "default_override_alpha_matches"
                          (if default-override-alpha-matches t :json-false)))))))))
    (kill-emacs 0)))

(add-hook 'window-setup-hook #'fs-oracle-run)
