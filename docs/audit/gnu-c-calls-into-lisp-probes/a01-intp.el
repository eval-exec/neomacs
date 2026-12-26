(progn (fset 'interactive-p (lambda () 'cell)) (print (condition-case e (funcall (make-byte-code '() "\164\207" [] 1)) (error (list 'err e)))))
