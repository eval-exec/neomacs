(let ((m (make-sparse-keymap)) log) (define-key m "b" 'b) (define-key m "a" 'a) (fset 'map-keymap-sorted (lambda (&rest a) (push 'sorted log))) (map-keymap #'ignore m t) (print log))
