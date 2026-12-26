(print (let ((n 0)) (advice-add 'record-window-buffer :before (lambda (&rest _) (setq n (1+ n)))) (set-window-buffer nil (get-buffer-create "rb")) n))
