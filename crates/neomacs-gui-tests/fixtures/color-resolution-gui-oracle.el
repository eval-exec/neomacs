;;; color-resolution-gui-oracle.el --- GNU GUI color-resolution parity -*- lexical-binding: t -*-

(require 'json)

(defun neomacs-color-oracle--run ()
  (condition-case err
      (progn
        (set-face-attribute 'default nil :foreground "#0000ff" :background "#ffffff")
        (switch-to-buffer (get-buffer-create "*color-resolution-oracle*"))
        (erase-buffer)
        (let* ((cases (append
                       '(("rgb-lower" . "rgb:ff/00/00")
                         ("rgb-upper" . "RGB:ff/00/00")
                         ("rgbi-upper" . "RGBI:1/0/0")
                         ("rgbi-mixed" . "Rgbi:0/1/0")
                         ("rgbi-mid-1" . "RGBI:0.5/0.25/0")
                         ("rgbi-mid-2" . "Rgbi:0.25/0.5/0.75")
                         ("rgbi-lower" . "rgbi:1/0/0")
                         ("leading-space" . " red")
                         ("capitalized" . "Red")
                         ("trailing-space" . "red ")
                         ("wide-hex" . "#000100020003")
                         ("short-hex" . "#fff")
                         ("empty" . "")
                         ("grey50" . "Grey50")
                         ("light-blue-space" . "light blue")
                         ("light-blue-camel" . "LightBlue"))
                       (when (eq system-type 'darwin)
                         '(("ns-red" . "1 0 0")
                           ("ns-half" . ".5 .5 .5")
                           ("ns-mixed" . "0 0.5 1")
                           ("ns-trailing" . "1 0 0 extra")
                           ("ns-quarters" . "0.25 0.5 0.75")
                           ("ns-short" . "1 0")
                           ("ns-out-of-range" . "2 0 0")
                           ("ns-negative" . "-0.5 0 0")
                           ("ns-leading-space" . " 1 0 0")))))
               (results
                (mapcar
                 (lambda (entry)
                   (let* ((key (car entry))
                          (spec (cdr entry))
                          (face (make-face (intern (concat "oracle-color-" key))))
                          (face-fg
                           (condition-case err
                               (progn
                                 (set-face-attribute face nil :foreground spec)
                                 (face-foreground face nil t))
                             (error (format "error:%S" err)))))
                     (insert (propertize key 'face face) "\n")
                     (cons
                      (intern key)
                      `((defined . ,(if (color-defined-p spec) t :json-false))
                        (values . ,(or (and (color-values spec) (vconcat (color-values spec))) :json-null))
                        (xw_defined . ,(if (xw-color-defined-p spec) t :json-false))
                        (xw_values . ,(or (and (xw-color-values spec) (vconcat (xw-color-values spec))) :json-null))
                        (spec_values . ,(or (and (color-values-from-color-spec spec)
                                                 (vconcat (color-values-from-color-spec spec)))
                                            :json-null))
                        (distance . ,(condition-case _
                                         (color-distance spec "black")
                                       (error "invalid")))
                        (face_fg . ,face-fg)))))
                 cases)))
          (goto-char (point-min))
          (redisplay t)
          (when (and (fboundp 'neomacs--write-frame-snapshot)
                     (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON"))
            (neomacs--write-frame-snapshot
             (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON") nil 'json))
          (when (and (fboundp 'neomacs--write-frame-snapshot)
                     (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_TXT"))
            (neomacs--write-frame-snapshot
             (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_TXT") nil 'text-faces))
          (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
            (insert
             (json-encode
              `((passed . t)
                (graphic . ,(if (display-graphic-p) t :json-false))
                ,@results))
             "\n"))
          (kill-emacs 0)))
    (error
     (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
       (insert (json-encode `((passed . :json-false)
                              (error . ,(format "%S" err))))
               "\n"))
     (kill-emacs 1))))

(run-at-time 0.1 nil #'neomacs-color-oracle--run)
