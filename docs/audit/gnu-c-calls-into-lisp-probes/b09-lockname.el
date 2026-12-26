(let ((create-lockfiles t) (f (make-temp-file "lk"))) (fmakunbound 'make-lock-file-name) (print (condition-case e (lock-file f) (error (car e)))))
