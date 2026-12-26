(progn (fmakunbound 'function-documentation) (print (condition-case e (documentation 'car t) (error e))))
