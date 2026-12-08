;;; neomacs-retina-repro.el --- Stock xwidget Retina probe -*- lexical-binding: t; -*-
(require 'xwidget)
(require 'json)
(require 'seq)

(defvar retina-widget nil)
(defvar retina-results nil)
(defvar retina-page
  (make-temp-file
   "neomacs-retina-" nil ".html"
   "<!doctype html><meta charset='utf-8'><title>Retina xwidget probe</title><style>html,body{margin:0;padding:0;background:#fff}body{box-sizing:border-box;border:4px solid red;min-height:100vh;font:16px sans-serif}</style><button onclick=\"this.textContent='clicked'\">Top-left click target</button><p>Red border should align with this Emacs window body.</p>"))

(defun retina-finish ()
  (with-temp-file (or (getenv "NEOMACS_RETINA_RESULT") "/tmp/neomacs-retina-result.json")
    (insert (json-serialize (vconcat (reverse retina-results)))))
  (delete-file retina-page)
  (unless (getenv "NEOMACS_RETINA_KEEP")
    (kill-emacs
     (if (and (= (length retina-results) 3)
              (seq-every-p
               (lambda (record)
                 (let ((widget (cdr (assq 'widget record)))
                       (dom (cdr (assq 'dom record))))
                   (and (= (cdr (assq 'width dom)) (aref widget 0))
                        (= (cdr (assq 'height dom)) (aref widget 1))
                        (= (cdr (assq 'dpr dom)) 2)
                        (= (cdr (assq 'visualScale dom)) 1))))
               retina-results))
         0 1))))

(defun retina-size ()
  (xwidget-resize retina-widget
                  (window-body-width nil t) (window-body-height nil t)))

(defun retina-sample (layout continuation)
  (let* ((window (get-buffer-window (xwidget-buffer retina-widget)))
         (info (xwidget-info retina-widget))
         (record `((layout . ,layout)
                   (body . ,(vector (window-body-width window t) (window-body-height window t)))
                   (body_edges . ,(vconcat (window-inside-pixel-edges window)))
                   (widget . ,(vector (aref info 2) (aref info 3)))
                   (vscroll . ,(window-vscroll window t))
                   (hscroll . ,(window-hscroll window)))))
    (xwidget-webkit-execute-script
     retina-widget
     "JSON.stringify({width:innerWidth,height:innerHeight,dpr:devicePixelRatio,visualScale:visualViewport.scale,cssZoom:getComputedStyle(document.documentElement).zoom})"
     (lambda (result)
       (push (append record `((dom . ,(json-parse-string result :object-type 'alist)))) retina-results)
       (funcall continuation)))))

(defun retina-split (side label next)
  (let ((new (split-window nil nil side)))
    (set-window-buffer (selected-window) (get-buffer-create "*Retina probe margin*"))
    (select-window new)
    (switch-to-buffer (xwidget-buffer retina-widget))
    (retina-size)
    ;; Return to the event loop before sampling the presented native view.
    (run-at-time 2 nil #'retina-sample label next)))

(run-at-time
 1 nil
 (lambda ()
   (set-frame-size (selected-frame) 90 44)
   (xwidget-webkit-browse-url (concat "file://" retina-page) t)
   (setq retina-widget (xwidget-webkit-current-session))
   (setq-local header-line-format "Retina probe: native view should begin below this header")
   (retina-size)
   (run-at-time
    2 nil #'retina-sample "single"
    (lambda ()
      (retina-split
       'right "right"
       (lambda () (retina-split 'below "lower-right" #'retina-finish)))))))

(unless (getenv "NEOMACS_RETINA_KEEP")
  (run-at-time 30 nil (lambda () (kill-emacs 1))))
