(let (log) (fset (quote read-minibuffer) (lambda (&rest a) (push a log) (quote cell))) (print (list (read t) log)))
