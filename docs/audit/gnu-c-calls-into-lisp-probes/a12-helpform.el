(let (log) (fset 'help-form-show (lambda () (push 'shown log))) (let ((help-form t) (unread-command-events (list help-char ?a))) (print (list (read-char) log))))
