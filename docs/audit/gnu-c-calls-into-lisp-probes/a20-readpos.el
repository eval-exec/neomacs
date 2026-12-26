(progn (fset 'read-minibuffer (lambda (p &rest _) (list 'rebound p))) (print (read-positioning-symbols t)))
