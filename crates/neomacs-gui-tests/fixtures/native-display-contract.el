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
                    x-resource-name (invocation-name))))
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
