(let ((f (make-temp-file "dale" nil ".el" "(setq dale-x 1)"))) (fset 'do-after-load-evaluation (lambda (_f) (error "boom"))) (print (condition-case e (progn (load f nil t) 'no-error) (error e))))
