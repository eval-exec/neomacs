(print (progn (split-window) (let ((n 0)) (advice-add 'window--pixel-to-total :before (lambda (&rest _) (setq n (1+ n)))) (delete-other-windows-internal) n)))
