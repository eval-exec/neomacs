(progn (fset 'oclosure-interactive-form (lambda (_f) (error "boom"))) (print (condition-case e (interactive-form (make-byte-code '() "\300\207" [1] 1 'tag)) (error (list 'err e)))))
