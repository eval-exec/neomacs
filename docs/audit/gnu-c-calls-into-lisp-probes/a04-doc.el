(progn (defun my-nodoc () nil) (let (log) (fset 'substitute-command-keys (lambda (s &rest _) (push (list 'called s) log) s)) (documentation 'my-nodoc) (print log)))
