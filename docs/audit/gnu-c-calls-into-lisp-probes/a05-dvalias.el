(let (log) (fset 'display-warning (lambda (&rest a) (push a log))) (defvar dw-a 1) (defvar dw-b 2) (defvaralias 'dw-a 'dw-b) (print log))
