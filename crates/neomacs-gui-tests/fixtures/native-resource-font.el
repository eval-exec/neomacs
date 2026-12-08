;;; native-resource-font.el --- Native resource at first allocation -*- lexical-binding: t -*-

(run-at-time
 0.2 nil
 (lambda ()
   (condition-case err
       (let* ((family (getenv "NEOMACS_GUI_RESOURCE_FAMILY"))
              (requested (getenv "NEOMACS_GUI_RESOURCE_FONT"))
              (control (font-info requested))
              (actual (font-info (face-attribute 'default :font))))
         (message "STARTUP-FONT native=%sx%s cell=%sx%s actual=%S control=%S parameters=%S"
                  (frame-native-width) (frame-native-height)
                  (frame-char-width) (frame-char-height) actual control (frame-parameters))
         (unless (equal (x-get-resource "font" "Font") requested)
           (error "Native resource lookup did not return %S" requested))
         (unless (and (equal (face-attribute 'default :family) family)
                      (= (frame-width) 80)
                      (vectorp actual) (vectorp control)
                      (= (aref actual 2) (aref control 2)))
           (error "Resource startup mismatch: family=%S wanted=%S columns=%S actual=%S control=%S"
                  (face-attribute 'default :family) family (frame-width) actual control))
         (let* ((geom (frame-geometry))
                (menu-bar-external (cdr (assq 'menu-bar-external geom)))
                (tool-bar-external (cdr (assq 'tool-bar-external geom)))
                (menu-bar-h (or (cddr (assq 'menu-bar-size geom)) 0))
                (tool-bar-h (or (cddr (assq 'tool-bar-size geom)) 0))
                (external-bar-h (+ (if menu-bar-external menu-bar-h 0)
                                   (if tool-bar-external tool-bar-h 0))))
           (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
             (insert (json-serialize
                      `((native_width . ,(frame-native-width))
                        (native_height . ,(frame-native-height))
                        (outer_width . ,(frame-outer-width))
                        (outer_height . ,(frame-outer-height))
                        (text_height . ,(frame-text-height))
                        (char_height . ,(frame-char-height))
                        (menu_bar_height . ,menu-bar-h)
                        (tool_bar_height . ,tool-bar-h)
                        (external_bar_height . ,external-bar-h)
                        (columns . ,(frame-width)) (family . ,family))))))
         (kill-emacs 0))
     (error (message "Resource startup font: %S" err) (kill-emacs 1)))))
