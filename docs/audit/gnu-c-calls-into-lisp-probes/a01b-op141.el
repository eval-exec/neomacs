(print (condition-case e (with-temp-buffer (let ((b (current-buffer))) (list (eq b (funcall (make-byte-code '() "\141\300\207" [nil] 1 ))) ))) (error (list 'err e))))
