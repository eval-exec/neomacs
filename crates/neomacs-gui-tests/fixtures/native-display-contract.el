;;; native-display-contract.el --- Native startup/font/resize contract -*- lexical-binding: t -*-

(defun neomacs-native-contract-await (predicate continuation deadline)
  (condition-case err
      (cond ((funcall predicate) (funcall continuation))
            ((> (float-time) deadline) (error "Native geometry did not settle"))
            (t (run-at-time 0.05 nil #'neomacs-native-contract-await
                            predicate continuation deadline)))
    (error (message "Native display contract: %S" err) (kill-emacs 1))))

(switch-to-buffer (get-buffer-create "*native-display-contract*"))
(insert "Native font selection and frame geometry\n")
(dotimes (i 30) (insert (format "Measured text row %02d\n" i)))
(goto-char (point-min))

(run-at-time
 0.1 nil
 (lambda ()
   (condition-case err
       (progn
         (unless (= (frame-width) 80)
           (error "Initial font geometry: expected 80 columns, got %S" (frame-width)))
         (unless (and (> (frame-char-width) 0) (> (frame-char-height) 0)
                      (fontp (face-attribute 'default :font)))
           (error "Initial frame has no opened default font"))
         ;; GNU defines `font-get-system-font' / `font-get-system-normal-font'
         ;; only where xsettings.c (X11/Linux) or haikufont.c is built, never
         ;; on macOS (NS) or Windows (w32).
         (when (memq system-type '(darwin windows-nt))
           (unless (and (not (fboundp 'font-get-system-font))
                        (not (fboundp 'font-get-system-normal-font)))
             (error "System font preference subrs must not be bound on %S" system-type)))
         ;; GNU `src/w32fns.c:7205-7216` (`Fx_open_connection`) strips the
         ;; `.exe' suffix from `invocation-name' and validates `x-resource-name'
         ;; from the stripped name (never `"neomacs-exe"').
         (when (eq system-type 'windows-nt)
           (when (string-suffix-p ".exe" (invocation-name) t)
             (error "Windows GUI invocation-name must strip .exe, got %S"
                    (invocation-name)))
           (when (string-suffix-p "-exe" x-resource-name t)
             (error "Windows GUI x-resource-name must not keep -exe, got %S"
                    x-resource-name))
           (unless (equal x-resource-name (invocation-name))
             (error "Windows GUI x-resource-name %S != invocation-name %S"
                    x-resource-name (invocation-name)))
           ;; GNU `src/w32reg.c:32-44, 137` (`SYSTEM_DEFAULT_RESOURCES`) +
           ;; `src/w32fns.c:883-927, 7197` (`add_system_logical_colors_to_map`):
           ;; default `neomacs` instance resolves `foreground`/`background` to
           ;; `"SystemWindowText"`/`"SystemWindow"` when resources are not
           ;; inhibited, custom `-name` gets nil, and `"SystemWindowText"`
           ;; resolves through every color/face path.
           (let ((fg-res (let ((inhibit-x-resources nil))
                           (x-get-resource "foreground" "Foreground")))
                 (bg-res (let ((inhibit-x-resources nil))
                           (x-get-resource "background" "Background")))
                 (custom-res (let ((inhibit-x-resources nil)
                                   (x-resource-name "custom-instance"))
                               (x-get-resource "foreground" "Foreground"))))
             (unless (equal fg-res "SystemWindowText")
               (error "Windows foreground resource expected SystemWindowText, got %S" fg-res))
             (unless (equal bg-res "SystemWindow")
               (error "Windows background resource expected SystemWindow, got %S" bg-res))
             (when custom-res
               (error "Windows custom instance must not get system defaults, got %S" custom-res))
             (unless (and (color-defined-p fg-res)
                          (color-defined-p (downcase fg-res))
                          (color-defined-p bg-res))
               (error "Windows logical system colors must be defined: fg=%S bg=%S" fg-res bg-res))
             (let ((fg-vals (color-values fg-res))
                   (fg-lower-vals (color-values (downcase fg-res)))
                   (defined (defined-colors)))
               (unless (and (listp fg-vals) (= (length fg-vals) 3)
                            (integerp (nth 0 fg-vals)) (<= 0 (nth 0 fg-vals)) (<= (nth 0 fg-vals) 65535)
                            (integerp (nth 1 fg-vals)) (<= 0 (nth 1 fg-vals)) (<= (nth 1 fg-vals) 65535)
                            (integerp (nth 2 fg-vals)) (<= 0 (nth 2 fg-vals)) (<= (nth 2 fg-vals) 65535)
                            (equal fg-vals fg-lower-vals))
                 (error "Windows color-values for %S invalid: %S vs %S"
                        fg-res fg-vals fg-lower-vals))
               (unless (and (member fg-res defined) (member "white" defined))
                 (error "Windows defined-colors must include %S and white" fg-res))
               ;; GNU `Fx_load_color_file` + `add_system_logical_colors_to_map` cons
               ;; onto the front of `w32-color-map`, and `xw-defined-colors` reverses
               ;; again: `(car w32-color-map)` is a System* entry while
               ;; `(car (defined-colors))` is the first `etc/rgb.txt` entry (`snow`).
               (unless (and (consp w32-color-map)
                            (stringp (caar w32-color-map))
                            (string-prefix-p "System" (caar w32-color-map)))
                 (error "Windows (car w32-color-map) expected System* entry, got %S"
                        (car w32-color-map)))
               (unless (equal (car defined) "snow")
                 (error "Windows (car (defined-colors)) expected \"snow\", got %S"
                        (car defined))))
             ;; GNU `x_to_w32_color` (`src/w32fns.c:938-969`): 8-bit truncation of
             ;; numeric specs, trailing-digit stripping, no whitespace trimming.
             (unless (equal (color-values "#000100020003") '(0 0 0))
               (error "Windows 8-bit numeric truncation mismatch: %S"
                      (color-values "#000100020003")))
             (unless (and (color-defined-p "red7")
                          (color-defined-p "SystemWindow2")
                          (not (color-defined-p " red"))
                          (not (color-defined-p "red ")))
               (error "Windows color resolution rules mismatch"))
             ;; Second `x-open-connection` must not reset user edits to `w32-color-map`,
             ;; and live edits to `w32-color-map` must be visible to color lookup
             ;; (GNU `w32_color_map_lookup`, `src/w32fns.c:858`, UNATTESTED).
             (let ((saved-map w32-color-map))
               (unwind-protect
                   (progn
                     (push '("NeomacsCustomTestColor" . 255) w32-color-map)
                     (unless (and (color-defined-p "NeomacsCustomTestColor")
                                  (equal (color-values "NeomacsCustomTestColor") '(65535 0 0))
                                  (equal (color-values "neomacscustomtestcolor2") '(65535 0 0)))
                       (error "Live w32-color-map edit not visible to color lookup: %S"
                              (color-values "NeomacsCustomTestColor")))
                     (x-open-connection "w32")
                     (unless (equal (cdr (assoc "NeomacsCustomTestColor" w32-color-map)) 255)
                       (error "Second x-open-connection clobbered w32-color-map"))
                     ;; Live w32-color-map + System* colors across display-supports-face-attributes-p,
                     ;; face-remapping-alist, and inline XBM/XPM image specs (Q4(a) + static parse sites).
                     (unless (display-supports-face-attributes-p
                              '(:foreground "NeomacsCustomTestColor"))
                       (error "display-supports-face-attributes-p failed for live w32-color-map color"))
                     (let* ((xbm-spec `(image :type xbm
                                              :data ,(unibyte-string 255 0 255 0 255 0 255 0)
                                              :width 8 :height 8
                                              :foreground ,fg-res :background ,bg-res))
                            (xpm-spec `(image :type xpm
                                              :data "/* XPM */\nstatic char *t[] = {\n\"2 1 2 1\",\n\"a c SystemWindow\",\n\"b s sym c #010203\",\n\"ab\"};\n"
                                              :color-symbols (("sym" . "NeomacsCustomTestColor"))))
                            (xbm-sz (image-size xbm-spec t))
                            (xpm-sz (image-size xpm-spec t)))
                       (unless (equal xbm-sz '(8 . 8))
                         (error "Windows XBM image with System* colors returned %S" xbm-sz))
                       (unless (equal xpm-sz '(2 . 1))
                         (error "Windows XPM image with System* + live color-symbols returned %S" xpm-sz))
                       (with-temp-buffer
                         (setq-local face-remapping-alist
                                     '((default (:foreground "NeomacsCustomTestColor"))))
                         (insert (propertize "X" 'display xbm-spec)
                                 (propertize "Y" 'display xpm-spec))
                         (save-window-excursion
                           (switch-to-buffer (current-buffer))
                           (redisplay t)))))
                 (setq w32-color-map saved-map)))
             (unless (integerp (color-distance fg-res bg-res))
               (error "Windows color-distance failed for %S / %S" fg-res bg-res))
             (let ((test-face (make-face 'neomacs-win-sys-color-test)))
               (set-face-attribute test-face nil :foreground fg-res :background bg-res)
               (unless (and (equal (face-foreground test-face nil t) fg-res)
                            (equal (face-background test-face nil t) bg-res))
                 (error "Windows face realization failed for %S / %S" fg-res bg-res)))
             (let ((inhibit-x-resources nil))
               (disable-theme 'user))))
         (when (eq system-type 'darwin)
           ;; GNU `ns_get_color` (`src/nsterm.m:2191-2265`): strict lowercase
           ;; prefixes (`RGB:`/`RGBI:` rejected) and `[0, 1]` decimal triples.
           (unless (and (not (color-defined-p "RGB:ff/00/00"))
                        (not (color-defined-p "RGBI:1/0/0"))
                        (equal (color-values "1 0 0") '(65535 0 0))
                        (equal (color-values ".5 .5 .5") '(32768 32768 32768))
                        (equal (color-values "1 0 0 extra") '(65535 0 0))
                        (equal (color-distance ".5 .5 .5" "black") 147446))
             (error "macOS Ns color resolution contract failed")))
         (let ((old-height (frame-native-height))
               (deadline (+ (float-time) 12)))
           (set-frame-width nil 91)
           (neomacs-native-contract-await
            (lambda () (and (= (frame-width) 91)
                            (= (frame-native-height) old-height)))
            (lambda ()
              (let ((height (face-attribute 'default :height)))
                (setq frame-inhibit-implied-resize nil)
                (set-face-attribute 'default nil :height (+ height 20))
                (neomacs-native-contract-await
                 (lambda () (and (= (frame-width) 91)
                                 (> (frame-native-height) old-height)))
                 (lambda ()
                   (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
                     (insert "{\"contract\":\"native-display\",\"columns\":91}\n"))
                   (neomacs--write-frame-snapshot
                    (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON") t 'json)
                   (run-at-time 0.2 nil #'kill-emacs 0))
                 deadline)))
            deadline)))
     (error (message "Native display contract: %S" err) (kill-emacs 1)))))
