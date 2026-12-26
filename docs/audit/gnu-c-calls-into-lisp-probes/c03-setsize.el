(print (progn (split-window) (let ((n 0)) (advice-add 'window--resize-root-window :before (lambda (&rest _) (setq n (1+ n)))) (set-frame-size nil 100 40) n)))
