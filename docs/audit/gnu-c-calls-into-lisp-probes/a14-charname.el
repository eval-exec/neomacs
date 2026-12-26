(let (log) (fset 'char-from-name (lambda (&rest a) (push a log) ?Z)) (print (list (read "?\\N{NOT A REAL NAME}") log)))
