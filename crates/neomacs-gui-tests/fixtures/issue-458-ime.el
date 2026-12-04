;;; issue-458-ime.el --- Native XIM regression -*- lexical-binding: t -*-
(load (expand-file-name "native-frame-focus.el"
                        (file-name-directory load-file-name)) nil t)
(global-set-key [f13]
                (lambda () (interactive)
                  (with-current-buffer "*focus-secondary*" (insert "F13"))))
