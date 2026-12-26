(let ((messages-buffer-name "*probe-log*")) (message "x") (print (with-current-buffer "*probe-log*" major-mode)))
