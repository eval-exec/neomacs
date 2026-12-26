(print (let ((kill-buffer-quit-windows t) (n 0)) (advice-add 'replace-buffer-in-windows :before (lambda (&rest _) (setq n (1+ n)))) (kill-buffer (get-buffer-create "kq")) n))
