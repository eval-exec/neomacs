;;; font-listing-gui-oracle.el --- GH #981 native font listing parity -*- lexical-binding: t -*-

;; `x-list-fonts' and `list-fonts' must enumerate the native catalog that
;; `find-font' and `font-info' already see, and the name `font-info' returns
;; must resolve back through `x-resolve-font-name' (Doom's
;; `doom-font-exists-p' chain).  Only fonts every macOS install ships are used.

(require 'json)

(defun neomacs-font-listing-oracle--vector (list)
  (if list (vconcat list) []))

(defun neomacs-font-listing-oracle--frame-sizes (family)
  "Measure the installed child frame font separately from `font-info' (#1356)."
  (let ((child (make-frame `((parent-frame . ,(selected-frame))
                             (minibuffer . ,(minibuffer-window))
                             (visibility . nil) (no-accept-focus . t)
                             (font . ,family) (fontsize . 17)
                             (width . 20) (height . 3)))))
    (unwind-protect
        (let ((measure (lambda (name size)
                         (set-frame-parameter child 'fontsize size)
                         (set-frame-parameter child 'font name)
                         (face-attribute 'default :height child))))
          ;; Switch away before reopening the same unsized family.
          (vector (face-attribute 'default :height child)
                  (funcall measure (concat family "-16") 0)
                  (funcall measure family 0)
                  (funcall measure (concat family "-14") 17)
                  (funcall measure family 17)
                  (funcall measure (concat family "-16") 0.1)
                  (funcall measure family 0.1)
                  (funcall measure (concat family "-16") 0.5)
                  (funcall measure family 0.5)))
      (delete-frame child))))

(defun neomacs-font-listing-oracle--family (family)
  (let* ((spec (font-spec :family family))
         (entity (find-font spec))
         (info (font-info family))
         (name (and info (aref info 0)))
         (sized-info (font-info (concat family ":pixelsize=14")))
         (sized-name (and sized-info (aref sized-info 0))))
    `((find-font . ,(if entity (font-get entity :family) :json-null))
      (font-info-name . ,(or name :json-null))
      (font-info-pixel-size . ,(if info (aref info 2) :json-null))
      (frame-sizes . ,(neomacs-font-listing-oracle--frame-sizes family))
      (x-list-fonts-family
       . ,(neomacs-font-listing-oracle--vector (x-list-fonts family)))
      (x-list-fonts-xlfd
       . ,(neomacs-font-listing-oracle--vector
           (x-list-fonts (format "-*-%s-*-*-*-*-*-*-*-*-*-*-*-*" family))))
      (x-list-fonts-maximum
       . ,(neomacs-font-listing-oracle--vector (x-list-fonts family nil nil 1)))
      (list-fonts-families
       . ,(neomacs-font-listing-oracle--vector
           (mapcar (lambda (font) (font-get font :family)) (list-fonts spec))))
      (resolve-font-info-name
       . ,(condition-case err (x-resolve-font-name name)
            (error (format "ERR %S" err))))
      (resolve-sized-name
       . ,(condition-case err (x-resolve-font-name sized-name)
            (error (format "ERR %S" err))))
      ;; Doom: (doom-font-exists-p "FAMILY:pixelsize=14")
      (doom-normalized
       . ,(condition-case err
              (let ((spec (font-spec :name (x-resolve-font-name sized-name))))
                (if (find-font spec) t :json-false))
            (error (format "ERR %S" err))))
      ;; Every driver gives a listed scalable entity `:size' 0.
      (find-font-size . ,(if entity (font-get entity :size) :json-null))
      ;; GNU hands pixel size 0, or a negative `open-font' operand, to the
      ;; native driver, which chooses what to open (CoreText: its default).
      (driver-chosen
       . ,(vconcat
           (mapcar #'neomacs-font-listing-oracle--opened-info
                   (list (font-info entity) (font-info spec)
                         (font-info (concat family ":pixelsize=0"))
                         (font-info (font-spec :family family :size 0))))))
      (open-font
       . ,(vconcat
           (mapcar (lambda (size)
                     (neomacs-font-listing-oracle--opened-object
                      (and entity (open-font entity size))))
                   '(nil -1 -15 -16 0 2)))))))

(defun neomacs-font-listing-oracle--opened-info (info)
  "SIZE and OPENED-NAME of `font-info' vector INFO."
  (if info (vector (aref info 2) (aref info 0)) :json-null))

(defun neomacs-font-listing-oracle--opened-object (font)
  "`:size' slot, `query-font' pixel size and name of FONT."
  (if font
      (let ((query (query-font font)))
        (vector (font-get font :size) (aref query 2) (aref query 0)))
    :json-null))

(defun neomacs-font-listing-oracle--listing-rules ()
  "GNU `x-list-fonts' and `list-fonts' rules on Menlo, which needs no
synthesized styles (`src/xfaces.c:1699-1784', `src/font.c:4404-4440')."
  (let ((spec (font-spec :family "Menlo"))
        (styles (lambda (fonts)
                  (vconcat (mapcar (lambda (font)
                                     (format "%s %s" (font-get font :weight)
                                             (font-get font :slant)))
                                   fonts)))))
    `((maximum-0 . ,(neomacs-font-listing-oracle--vector
                     (x-list-fonts "Menlo" nil nil 0)))
      (maximum-2 . ,(neomacs-font-listing-oracle--vector
                     (x-list-fonts "Menlo" nil nil 2)))
      (face-sized . ,(neomacs-font-listing-oracle--vector
                      (x-list-fonts "Menlo" 'default)))
      (face-width-2 . ,(neomacs-font-listing-oracle--vector
                        (x-list-fonts "Menlo" 'default nil nil 2)))
      (sized-pattern . ,(neomacs-font-listing-oracle--vector
                         (x-list-fonts "-*-Menlo-*-*-*-*-14-*-*-*-*-*-*-*")))
      ;; The scalable size is set on a copy (`copy_font_spec').
      (entity-size-after-face . ,(font-get (car (list-fonts spec)) :size))
      (list-num-1 . ,(funcall styles (list-fonts spec nil 1)))
      (list-num-0 . ,(neomacs-font-listing-oracle--vector (list-fonts spec nil 0)))
      (list-prefer-bold
       . ,(funcall styles (list-fonts spec nil nil (font-spec :weight 'bold))))
      ;; A listed face that CoreText knows only by PostScript name opens and
      ;; reports like GNU after listing (Neomacs materializes it lazily).
      (listed-face-opened
       . ,(let ((entity (car (list-fonts (font-spec :family "PingFang MO"
                                                    :weight 'thin)))))
            (if entity
                (vector (neomacs-font-listing-oracle--opened-object
                         (open-font entity 14))
                        (neomacs-font-listing-oracle--opened-info
                         (font-info entity)))
              :json-null))))))

(defun neomacs-font-listing-oracle--run ()
  (condition-case err
      (let ((results
             (mapcar (lambda (family)
                       (cons family (neomacs-font-listing-oracle--family family)))
                     '("Menlo" "Monaco"))))
        (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
          (insert
           (json-encode
            `((passed . t)
              (graphic . ,(if (display-graphic-p) t :json-false))
              (frame-fontsize . ,(or (frame-parameter nil 'fontsize) :json-null))
              (listing-rules . ,(neomacs-font-listing-oracle--listing-rules))
              ,@results))
           "\n"))
        (kill-emacs 0))
    (error
     (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
       (insert (json-encode `((passed . :json-false)
                              (error . ,(format "%S" err))))
               "\n"))
     (kill-emacs 1))))

(run-at-time 0.1 nil #'neomacs-font-listing-oracle--run)
